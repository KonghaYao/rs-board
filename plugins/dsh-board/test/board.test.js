import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { once } from 'node:events'
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { createServer } from 'node:http'
import { join } from 'node:path'
import test from 'node:test'
import { boardUrl, readBoard } from '../board.js'

async function mock(t, reply = (_, res) => res.end('{}')) {
  const requests = []
  const server = createServer((req, res) => {
    const url = new URL(req.url, 'http://localhost')
    requests.push({
      method: req.method,
      path: url.pathname,
      query: Object.fromEntries(url.searchParams),
      headers: req.headers,
    })
    reply(req, res)
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  t.after(() => {
    server.closeAllConnections()
    server.close()
  })
  const env = { BOARD_URL: 'http://127.0.0.1:' + server.address().port + '/api/board/' }
  return { env, requests, read: (options) => readBoard(options, env) }
}

test('status is local, strips credentials, and ignores client-selected servers', async () => {
  assert.equal(boardUrl({}), 'http://127.0.0.1:4100/api/board')
  const env = {
    BOARD_URL: 'https://name:secret@board.invalid/custom/api/?token=secret#secret',
    BOARD_TOKEN: 'secret',
    BOARD_PROFILE: 'alice',
  }
  assert.deepEqual(await readBoard({ view: 'status', url: 'https://other.invalid/' }, env), {
    url: 'https://board.invalid/custom/api',
    profile: 'alice',
  })
  assert.throws(() => boardUrl({ BOARD_URL: 'file:///tmp/secrets' }), /BOARD_URL/)
})

test('vb credentials are scoped to the exact board and refreshed after restarts', async (t) => {
  const { env, read, requests } = await mock(t)
  const config = await mkdtemp(join(process.cwd(), '.board-test-'))
  t.after(() => rm(config, { recursive: true, force: true }))
  env.XDG_CONFIG_HOME = config
  env.BOARD_PROFILE = 'reader'
  const url = boardUrl(env)
  const file = createHash('sha256').update(url).digest('hex').slice(0, 32) + '.json'
  async function save(folder, data) {
    const dir = join(config, 'board', folder)
    await mkdir(dir, { recursive: true })
    await writeFile(join(dir, file), JSON.stringify(data))
  }
  async function check(expected) {
    await read({ view: 'me' })
    const { headers } = requests.at(-1)
    assert.equal(headers.authorization, expected)
    assert.equal(headers['x-board-profile'], 'reader')
  }
  await save('local', { url: 'https://other.invalid', token: 'other' })
  await save('tokens', { token: 'expiring', expiresAt: Date.now() + 1000 })
  await check(undefined)
  await save('tokens', { token: 'cached', expiresAt: Date.now() + 600_000 })
  await check('Bearer cached')
  await save('local', { url, token: 'local-1' })
  await check('Bearer local-1')
  await save('local', { url, token: 'local-2' })
  await check('Bearer local-2')
  env.BOARD_TOKEN = 'explicit'
  await check('Bearer explicit')
})

test('each view sends only its supported query fields, with distinct cursor semantics', async (t) => {
  const { read, requests } = await mock(t, (_, res) => res.end('{"cursor":"42","older":"4.1"}'))
  const args = { channel: 'a/b', text: '评审&state=ready', cursor: '4.1', state: 'blocked', kind: 'unread' }
  const { channel, text } = args
  const before = { before: '4.1', limit: '50' }
  const after = { after: '4.1', limit: '100' }
  for (const [view, path, query] of [
    ['threads', '/threads', { channel, text, ...before }],
    ['thread', '/messages/14', {}],
    ['channels', '/channels', after],
    ['actors', '/actors', after],
    ['inbox', '/me/inbox', { unread: 'true', ...before }],
    ['follows', '/me/inbox/follows', before],
    ['tasks', '/tasks', { channel, state: 'blocked', after: '4.1', limit: '50' }],
    ['events', '/events', { channel, text, all: 'true', last: '100' }],
    ['schedules', '/schedules', { channel, all: 'true' }],
    ['me', '/me', {}],
    ['schemas', '/schemas', {}],
    ['grants', '/grants', {}],
    ['watchers', '/watchers', {}],
  ]) {
    assert.deepEqual(await read({ ...args, id: '14', view }), { cursor: '42', older: '4.1' })
    assert.equal(requests.at(-1).method, 'GET')
    assert.equal(requests.at(-1).path, '/api/board' + path)
    assert.deepEqual(requests.at(-1).query, query)
  }
  await read({ view: 'tasks' })
  assert.equal(requests.at(-1).query.state, 'all')
  await read({ view: 'events', kind: 'history' })
  assert.deepEqual(requests.at(-1).query, { all: 'true', after: '0' })
  await read({ view: 'events', kind: 'history', cursor: '200' })
  assert.deepEqual(requests.at(-1).query, { all: 'true', after: '200' })
})

test('sync providers come from discovery on standalone Board', async (t) => {
  const sources = [{ key: 'team', platform: 'github' }]
  const { read, requests } = await mock(t, (_, res) => res.end(JSON.stringify({ sync: sources })))
  assert.deepEqual(await read({ view: 'syncs' }), { sources, syncs: [], managed: false })
  assert.equal(requests[0].path, '/api/board')
})

test('requests cannot select paths or forward credentials through redirects', async (t) => {
  const { env, read, requests } = await mock(t, (_, res) => {
    res.writeHead(302, { location: '/other' })
    res.end('sensitive')
  })
  env.BOARD_TOKEN = 'sensitive'
  for (const view of ['__proto__', 'constructor', '../grants', 'https://other.invalid']) {
    await assert.rejects(read({ view }), /视图/)
  }
  for (const view of ['attachment', 'thread']) {
    for (const id of ['.', '..', '%2e%2e', 'x/../../grants', 'x?limit=1', '//evil', '\\x', ['12']]) {
      await assert.rejects(read({ view, id }), /ID/)
    }
  }
  assert.equal(requests.length, 0)
  await assert.rejects(read({ view: 'me', url: 'file:///x', path: '/grants' }), /HTTP 302/)
  assert.equal(requests.length, 1)
  assert.equal(requests[0].path, '/api/board/me')
})

test('remote errors and invalid JSON do not include response bodies or tokens', async (t) => {
  const { env, read } = await mock(t, (req, res) => {
    res.writeHead(req.url.endsWith('/grants') ? 403 : 200)
    res.end('unexpected response: ' + req.headers.authorization)
  })
  env.BOARD_TOKEN = 'sensitive'
  for (const [view, reason] of [
    ['grants', /HTTP 403/],
    ['me', /JSON/],
  ]) {
    await assert.rejects(read({ view }), (error) => {
      assert.match(error.message, reason)
      assert.doesNotMatch(error.message, /sensitive/)
      return true
    })
  }
})

test('attachment names, MIME types and bytes survive a JSON round trip', async (t) => {
  const { read, requests } = await mock(t, (_, res) => {
    res.writeHead(200, {
      'Content-Type': 'image/png',
      'Content-Disposition': "attachment; filename*=UTF-8''" + encodeURIComponent('设计 01.png'),
    })
    res.end(Buffer.from([0, 128, 255]))
  })
  assert.deepEqual(await read({ view: 'attachment', id: 'rS_E-12' }), {
    name: '设计 01.png',
    type: 'image/png',
    data: 'AID/',
  })
  assert.equal(requests.at(-1).path, '/api/board/attachments/rS_E-12')
})

test('4 MiB attachment limit applies to both fixed-length and chunked responses', async (t) => {
  const { read } = await mock(t, (req, res) => {
    const bytes = Buffer.alloc(4 * 1024 * 1024 + 1)
    if (req.url.endsWith('/chunked')) res.writeHead(200, { 'Transfer-Encoding': 'chunked' })
    res.end(bytes)
  })
  for (const id of ['chunked', 'fixed']) {
    await assert.rejects(read({ view: 'attachment', id }), /4 MiB/)
  }
})
