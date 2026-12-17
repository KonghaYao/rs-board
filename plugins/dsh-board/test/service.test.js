import assert from 'node:assert/strict'
import { execFileSync, spawn } from 'node:child_process'
import { once } from 'node:events'
import { existsSync } from 'node:fs'
import { mkdir, mkdtemp, rm } from 'node:fs/promises'
import { createServer } from 'node:net'
import { delimiter, join, resolve } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import test from 'node:test'
import { setTimeout as delay } from 'node:timers/promises'
import { apply, inject } from '../index.js'
import { createBoardService } from '../service.js'

const name = process.platform === 'win32' ? 'vb.exe' : 'vb'
const bin = process.env.DSH_BOARD_TEST_BIN
  ? resolve(process.env.DSH_BOARD_TEST_BIN)
  : (process.env.PATH || '')
      .split(delimiter)
      .filter(Boolean)
      .map((dir) => resolve(dir, name))
      .find(existsSync)
const real = { skip: bin ? false : 'Set DSH_BOARD_TEST_BIN or put vb on PATH' }

// Probe by binding. Never send a request to an existing listener on the host.
async function portAvailable() {
  const server = createServer()
  server.listen(4100, '127.0.0.1')
  try {
    await once(server, 'listening')
  } catch (error) {
    if (error.code === 'EADDRINUSE') return false
    throw error
  }
  await new Promise((resolve) => server.close(resolve))
  return true
}

async function sandbox(t) {
  const home = await mkdtemp(join(process.cwd(), '.board-service-'))
  t.after(() => rm(home, { recursive: true, force: true }))
  const env = {
    ...process.env,
    HOME: home,
    USERPROFILE: home,
    XDG_CONFIG_HOME: join(home, '.config'),
    DSH_HOME: home,
  }
  for (const key of Object.keys(env)) {
    if (key.startsWith('BOARD_') || key.startsWith('DSH_BOARD_')) delete env[key]
  }
  if (bin) env.DSH_BOARD_BIN = bin
  return env
}

test('a missing executable reports how to configure vb and leaves no listener', async (t) => {
  if (!(await portAvailable())) return t.skip('Port 4100 in use')
  const env = await sandbox(t)
  const service = createBoardService({ bin: join(env.HOME, 'missing-vb') }, env)
  try {
    await assert.rejects(service.read({ view: 'threads' }), /DSH_BOARD_BIN/)
  } finally {
    await service.dispose()
  }
  assert.ok(await portAvailable())
})

test('a configured BOARD_URL never starts a local server, even when unreachable', async (t) => {
  const env = await sandbox(t)
  env.BOARD_URL = 'http://127.0.0.1:0/api/board'
  const service = createBoardService({ bin: join(env.HOME, 'missing-vb') }, env)
  try {
    assert.deepEqual(await service.read({ view: 'status' }), {
      url: env.BOARD_URL,
      managed: false,
      profile: '',
    })
    await assert.rejects(service.read({ view: 'me' }), /BOARD_URL/)
    assert.ok(!existsSync(join(env.HOME, 'board')))
  } finally {
    await service.dispose()
  }
})

test('parallel reads wait for credentials while SQLite startup is blocked', real, async (t) => {
  if (!(await portAvailable())) return t.skip('Port 4100 in use')
  const env = await sandbox(t)
  const dir = join(env.DSH_HOME, 'board')
  await mkdir(dir)
  const db = new DatabaseSync(join(dir, 'local.db'))
  const service = createBoardService({}, env)
  try {
    // Hold the real server between bind() and identity.save(). A TCP-only
    // readiness check sends all eight reads without a token in this window.
    db.exec('BEGIN EXCLUSIVE')
    const reads = Promise.allSettled(Array.from({ length: 8 }, () => service.read({ view: 'threads' })))
    await delay(300)
    db.exec('ROLLBACK')
    for (const result of await reads) {
      if (result.status === 'rejected') throw result.reason
      assert.deepEqual(result.value.threads, [])
    }
  } finally {
    db.close()
    await service.dispose()
  }
})

test('parallel reads lazily start one durable board, borrowed clients leave it running', real, async (t) => {
  if (!(await portAvailable())) return t.skip('Port 4100 in use')
  const env = await sandbox(t)
  const owner = createBoardService({}, env)
  const borrower = createBoardService({ bin: join(env.HOME, 'missing-vb') }, env)
  const threads = { view: 'threads' }
  const status = { view: 'status' }
  const listeners = process.listenerCount('exit')
  try {
    assert.ok(await portAvailable())
    const pages = await Promise.all(Array.from({ length: 8 }, () => owner.read(threads)))
    for (const page of pages) assert.deepEqual(page.threads, [])
    assert.equal(process.listenerCount('exit'), listeners + 1)
    assert.equal((await owner.read(status)).managed, true)
    assert.equal((await borrower.read(status)).managed, false)
    assert.deepEqual((await borrower.read(threads)).threads, [])
    await borrower.dispose()
    await assert.rejects(borrower.read(threads), /已停止/)
    assert.ok((await owner.read({ view: 'me' })).actor)
  } finally {
    await borrower.dispose()
    await owner.dispose()
  }
  assert.equal(process.listenerCount('exit'), listeners)
  assert.ok(await portAvailable())
  assert.ok(existsSync(join(env.DSH_HOME, 'board')))
})

// Only seed the test's own random-port process. The plugin then opens that
// data directory through its ordinary lazy startup path.
test('DSH GET route reads a live external board and the plugin reopens its data', real, async (t) => {
  if (!(await portAvailable())) return t.skip('Port 4100 in use')
  const env = await sandbox(t)
  const dir = join(env.DSH_HOME, 'board')
  const child = spawn(bin, ['serve', '--dir', dir, '--port', '0', '--no-inspect', '--no-open'], {
    env,
    cwd: env.HOME,
    stdio: ['ignore', 'pipe', 'inherit'],
  })
  const closed = once(child, 'close')
  let route, dispose
  try {
    const [output] = await once(child.stdout, 'data', { signal: AbortSignal.timeout(10_000) })
    const url = output.toString().match(/http:\/\/127\.0\.0\.1:\d+\/api\/board/)[0]
    execFileSync(bin, ['post', 'test', 'persistent message', '--url', url, '--json'], { env, cwd: env.HOME })
    const ctx = {
      effect(fn) {
        dispose = fn()
      },
      connection: {
        fetch: {
          register(value) {
            route = value
          },
        },
      },
    }
    // apply snapshots the environment synchronously. Never copy the user's
    // BOARD_TOKEN to this temporary server.
    const original = process.env
    try {
      process.env = { ...env, BOARD_URL: url }
      apply(ctx, { profile: 'reader' })
    } finally {
      process.env = original
    }
    assert.deepEqual(inject, ['connection'])
    assert.equal(route.path, '/api/rs-board.read')
    assert.deepEqual(route.methods, ['GET'])
    const read = (view) => route.fetch(new Request('http://dsh.local' + route.path + '?view=' + view))
    const response = await read('threads')
    assert.equal(response.headers.get('cache-control'), 'no-store')
    assert.equal(response.status, 200)
    assert.equal((await response.json()).threads[0].message.text, 'persistent message')
    assert.deepEqual(await (await read('status')).json(), { url, profile: 'reader', managed: false })
    const failure = await read('unsupported')
    assert.equal(failure.status, 502)
    assert.match((await failure.json()).error, /视图/)
    await dispose()
    assert.equal((await read('threads')).status, 502)
    assert.equal(child.exitCode, null)
    assert.equal(child.signalCode, null)
    assert.ok(await portAvailable())
  } finally {
    child.kill()
    await closed
  }
  const reopened = createBoardService({}, env)
  try {
    const { threads } = await reopened.read({ view: 'threads' })
    assert.equal(threads[0].message.text, 'persistent message')
    assert.equal((await reopened.read({ view: 'status' })).managed, true)
  } finally {
    await reopened.dispose()
  }
  assert.ok(await portAvailable())
})

test('host process exit also releases a managed board without explicit disposal', real, async (t) => {
  if (!(await portAvailable())) return t.skip('Port 4100 in use')
  const env = await sandbox(t)
  const source = new URL('../service.js', import.meta.url).href
  execFileSync(
    process.execPath,
    [
      '--input-type=module',
      '-e',
      `
    import { createBoardService } from ${JSON.stringify(source)}
    const service = createBoardService()
    const { managed } = await service.read({ view: 'status' })
    process.exit(managed ? 0 : 1)
  `,
    ],
    { cwd: env.HOME, env, timeout: 15_000 },
  )
  for (let i = 0; i < 100; i++) {
    if (await portAvailable()) return
    await delay(50)
  }
  assert.fail('The managed board continued listening after host exit')
})
