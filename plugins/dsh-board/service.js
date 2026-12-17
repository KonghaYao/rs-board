import { spawn } from 'node:child_process'
import { connect } from 'node:net'
import { homedir } from 'node:os'
import { join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { resolveBinary } from './binary.js'
import { readBoard } from './board.js'

function listening() {
  return new Promise((resolve) => {
    const socket = connect(4100, '127.0.0.1')
    socket.once('connect', () => {
      socket.destroy()
      resolve(true)
    })
    socket.once('error', () => resolve(false))
  })
}

// vb binds its socket before opening SQLite and saving the local token.
// Its startup message is emitted only after both operations have finished.
function ready(child) {
  return new Promise((resolve, reject) => {
    const lines = createInterface({ input: child.stdout })
    const timeout = setTimeout(() => finish(new Error('等待 vb 启动超时。')), 30_000)
    function finish(error) {
      clearTimeout(timeout)
      child.off('close', failed)
      lines.close()
      child.stdout.resume()
      if (error) reject(error)
      else resolve()
    }
    function failed(error) {
      if (error?.code === 'ENOENT') return finish(new Error('找不到 vb，请检查 DSH_BOARD_BIN 的路径。'))
      if (error?.code === 'EACCES')
        return finish(new Error('vb 没有执行权限，请检查文件权限或设置 DSH_BOARD_BIN。'))
      finish(new Error('vb 启动失败，请检查二进制平台、数据目录和 4100 端口。'))
    }
    child.once('error', failed)
    child.once('close', failed)
    lines.on('line', (line) => {
      if (line.includes('http://127.0.0.1:4100/api/board')) finish()
    })
  })
}

// One lazy, durable instance per host. Explicit targets are never started or stopped.
export function createBoardService(config = {}, env = process.env) {
  const options = { ...env }
  if (config.url) options.BOARD_URL = config.url
  if (config.profile) options.BOARD_PROFILE = config.profile
  const home = env.DSH_HOME || join(env.USERPROFILE || env.HOME || homedir(), '.dsh')
  const dir = resolve(config.dir || env.DSH_BOARD_DIR || join(home, 'board'))
  const controller = new AbortController()
  let owned,
    starting,
    closed = false

  async function start() {
    if (await listening()) return
    if (closed) throw new Error('Board 已停止')
    const exe = config.bin || (await resolveBinary(home, options, controller.signal))
    if (closed) throw new Error('Board 已停止')
    const child = spawn(exe, ['serve', '--no-open', '--no-inspect', '--dir', dir, '--port', '4100'], {
      windowsHide: true,
      stdio: ['ignore', 'pipe', 'ignore'],
      env: options,
    })
    owned = child
    const terminate = () => child.kill()
    process.once('exit', terminate)
    child.once('close', () => {
      process.off('exit', terminate)
      if (owned === child) owned = undefined
    })
    try {
      await ready(child)
    } catch (error) {
      child.kill()
      if (owned === child) owned = undefined
      throw error
    }
  }

  async function ensureRunning() {
    if (closed) throw new Error('Board 已停止')
    if (options.BOARD_URL || (owned && !starting)) return
    starting ??= start().finally(() => {
      starting = undefined
    })
    await starting
  }

  return {
    async read(query) {
      await ensureRunning()
      const result = await readBoard(query, options)
      return query.view === 'status' ? { ...result, managed: !!owned } : result
    },
    async dispose() {
      closed = true
      controller.abort()
      const child = owned
      if (!child) return
      await new Promise((resolve) => {
        child.once('close', resolve)
        child.kill()
      })
    },
  }
}
