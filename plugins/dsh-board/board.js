// This module runs in the DSH host. The web panel selects a view, never a URL.
import { createHash } from 'node:crypto'
import { readFile } from 'node:fs/promises'
import { join } from 'node:path'

const MAX_FILE = 4 * 1024 * 1024
const DEFAULT_BOARD = 'http://127.0.0.1:4100/api/board'

export function boardUrl(env = process.env) {
  try {
    const url = new URL(env.BOARD_URL || DEFAULT_BOARD)
    if (url.protocol === 'http:' || url.protocol === 'https:') {
      return url.origin + url.pathname.replace(/\/+$/, '')
    }
  } catch {}
  throw new Error('请将 BOARD_URL 设为 Board 的 HTTP 或 HTTPS API 地址')
}

// Same lookup order as board-client. Read on each request because vb serve
// issues a new local credential whenever the server starts.
async function tokenFor(base, env) {
  if (env.BOARD_TOKEN) return env.BOARD_TOKEN
  const home = env.HOME || env.USERPROFILE
  const config = env.XDG_CONFIG_HOME || (home && join(home, '.config'))
  if (!config) return
  const file = createHash('sha256').update(base).digest('hex').slice(0, 32) + '.json'
  async function read(dir) {
    try {
      return JSON.parse(await readFile(join(config, 'board', dir, file), 'utf8'))
    } catch {
      return null
    }
  }
  if (['127.0.0.1', 'localhost', '[::1]'].includes(new URL(base).hostname)) {
    const local = await read('local')
    if (local?.url === base && local.token) return local.token
  }
  const saved = await read('tokens')
  if (saved?.expiresAt > Date.now() + 300_000) return saved.token
}

function endpoint({ view, id, channel, text, cursor, state, kind }) {
  switch (view) {
    case 'threads':
      return ['/threads', { channel, text, before: cursor, limit: 50 }]
    case 'thread':
    case 'attachment':
      if (typeof id !== 'string' || !/^[A-Za-z0-9_-]+$/.test(id)) {
        throw new Error('无效的消息或附件 ID')
      }
      return [view === 'thread' ? '/messages/' + id : '/attachments/' + id]
    case 'channels':
      return ['/channels', { after: cursor, limit: 100 }]
    case 'actors':
      return ['/actors', { after: cursor, limit: 100 }]
    case 'tasks':
      return ['/tasks', { channel, state: state || 'all', after: cursor, limit: 50 }]
    case 'inbox': {
      const filter = ['read', 'unread', 'snoozed'].includes(kind) ? { [kind]: true } : {}
      return ['/me/inbox', { ...filter, before: cursor, limit: 50 }]
    }
    case 'follows':
      return ['/me/inbox/follows', { before: cursor, limit: 50 }]
    case 'schedules':
      return ['/schedules', { channel, all: true }]
    case 'events': {
      // Board's historical feed advances by sequence number, including
      // filtered-out events. It has no backwards cursor.
      const page = kind === 'history' ? { after: cursor || '0' } : { last: 100 }
      return ['/events', { channel, text, all: true, ...page }]
    }
    case 'syncs':
      return [''] // Standalone Board lists providers at the API root.
    case 'schemas':
    case 'watchers':
    case 'grants':
    case 'me':
      return ['/' + view]
    default:
      throw new Error('未知的 Board 视图')
  }
}

function fileName(response) {
  const disposition = response.headers.get('content-disposition') || ''
  const name = /filename\*=UTF-8''([^;]+)/i.exec(disposition)
  if (name) {
    try {
      return decodeURIComponent(name[1])
    } catch {}
  }
  return /filename="([^"]+)"/i.exec(disposition)?.[1] || 'file'
}

async function attachment(response) {
  const tooLarge = new Error('Board 附件超过 4 MiB')
  if (Number(response.headers.get('content-length')) > MAX_FILE) {
    await response.body?.cancel()
    throw tooLarge
  }
  const chunks = []
  let size = 0
  for await (const chunk of response.body) {
    size += chunk.length
    if (size > MAX_FILE) throw tooLarge
    chunks.push(chunk)
  }
  return {
    data: Buffer.concat(chunks).toString('base64'),
    type: response.headers.get('content-type') || 'application/octet-stream',
    name: fileName(response),
  }
}

export async function readBoard(request, env = process.env) {
  const base = boardUrl(env)
  const profile = env.BOARD_PROFILE || ''
  if (request?.view === 'status') return { url: base, profile }

  const [path, fields = {}] = endpoint(request || {})
  const url = new URL(base + path)
  for (const [name, value] of Object.entries(fields)) {
    if (value != null && value !== '') url.searchParams.set(name, String(value))
  }
  const token = await tokenFor(base, env)
  const headers = {}
  if (token) headers.authorization = 'Bearer ' + token
  if (profile) headers['x-board-profile'] = profile
  const options = { headers, redirect: 'manual', signal: AbortSignal.timeout(15_000) }

  let response
  try {
    response = await fetch(url, options)
  } catch {
    throw new Error('无法连接 Board，请检查 vb serve 和 BOARD_URL')
  }

  if (!response.ok) {
    await response.body?.cancel()
    const reason =
      {
        400: '请检查筛选条件或分页位置',
        401: '请检查 BOARD_TOKEN 或本机 vb 登录信息',
        403: '当前身份没有读取权限',
        404: '内容不存在或不可见',
      }[response.status] || '请检查 Board 服务和 API 地址'
    throw new Error(`Board HTTP ${response.status} · ${reason}`)
  }
  if (request.view === 'attachment') return attachment(response)
  const body = await response.json().catch(() => {
    throw new Error('Board 没有返回有效的 JSON，请检查 BOARD_URL 是否指向 API')
  })
  return request.view === 'syncs' ? { sources: body.sync || [], syncs: [], managed: false } : body
}
