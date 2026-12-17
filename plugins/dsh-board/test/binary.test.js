import assert from 'node:assert/strict'
import { existsSync } from 'node:fs'
import { mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises'
import { basename, join } from 'node:path'
import test from 'node:test'
import { resolveBinary } from '../binary.js'

async function setup(t) {
  const home = await mkdtemp(join(process.cwd(), '.board-bin-'))
  t.after(() => rm(home, { recursive: true, force: true }))
  const env = { HOME: home }
  const controller = new AbortController()
  const resolve = (platform) => resolveBinary(home, env, controller.signal, platform)
  return { home, env, resolve, controller }
}

test('explicit and PATH binaries need no GitHub request', async (t) => {
  const { home, env, resolve } = await setup(t)
  const fetch = t.mock.method(globalThis, 'fetch', () => assert.fail())
  env.DSH_BOARD_BIN = '/my/custom/vb'
  assert.equal(await resolve('linux-x64'), env.DSH_BOARD_BIN)
  delete env.DSH_BOARD_BIN
  env.PATH = home
  await writeFile(join(home, 'vb'), '', { mode: 0o755 })
  assert.equal(await resolve('linux-x64'), join(home, 'vb'))
  delete env.PATH
  await assert.rejects(resolve('darwin-x64'), /DSH_BOARD_BIN/)
  assert.equal(fetch.mock.callCount(), 0)
})

test('download failures do not install a partial or mismatched binary', async (t) => {
  const { home, resolve } = await setup(t)
  const mock = t.mock.method(globalThis, 'fetch', () => new Response('', { status: 404 }))
  await assert.rejects(resolve('linux-arm64'), /GitHub HTTP 404/)
  mock.mock.mockImplementation(() => new Response('wrong zip'))
  await assert.rejects(resolve('linux-arm64'), /ZIP 的 SHA-256 不匹配/)
  assert.equal(existsSync(join(home, 'bin')), false)
})

test('a pending download is cancelled when the plugin stops', async (t) => {
  const { resolve, controller } = await setup(t)
  t.mock.method(
    globalThis,
    'fetch',
    (_, { signal }) =>
      new Promise((_, reject) => {
        signal.addEventListener('abort', () => reject(signal.reason))
      }),
  )
  const pending = resolve('darwin-arm64')
  controller.abort(new Error('cancelled'))
  await assert.rejects(pending, /cancelled/)
})

const assets = process.env.DSH_BOARD_TEST_ASSETS
for (const [platform, target] of Object.entries({
  'linux-x64': 'linux-amd64',
  'linux-arm64': 'linux-arm64',
  'darwin-arm64': 'macos-arm64',
  'win32-x64': 'windows-amd64',
})) {
  const scenario = assets
    ? 'downloads, reuses and repairs the pinned binary'
    : 'uses the release URL and rejects a bad download'
  test(`${target} ${scenario}`, async (t) => {
    const { home, resolve } = await setup(t)
    const name = 'rs-board-' + target + '.zip'
    const url = 'https://github.com/KonghaYao/rs-board/releases/download/v0.90.0/' + name
    const mock = t.mock.method(globalThis, 'fetch', async (address) => {
      assert.equal(address, url)
      return new Response(assets ? await readFile(join(assets, name)) : 'test only')
    })
    if (!assets) {
      await assert.rejects(resolve(platform), /ZIP 的 SHA-256 不匹配/)
      assert.equal(mock.mock.calls[0].arguments[0], url)
      return
    }
    const path = await resolve(platform)
    assert.equal(basename(path), platform.startsWith('win32') ? 'vb.exe' : 'vb')
    assert.equal(path, join(home, 'bin', 'rs-board', 'v0.90.0', target, basename(path)))
    if (process.platform !== 'win32') assert.ok((await stat(path)).mode & 0o100)
    assert.equal(await resolve(platform), path)
    assert.equal(mock.mock.callCount(), 1)
    await writeFile(path, 'broken cache')
    assert.equal(await resolve(platform), path)
    assert.equal(mock.mock.callCount(), 2)
    assert.ok((await stat(path)).size > 1_000_000)
  })
}
