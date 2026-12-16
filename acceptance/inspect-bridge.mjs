// Vitest setup file. Record the client options chosen by the test fixture and
// substitute a standalone native inspector for its TypeScript server factory.
import { vi } from 'vitest'
import { spawn } from 'node:child_process'
import { once } from 'node:events'

const options = vi.hoisted(() => new WeakMap())

vi.mock('../src/client/client.ts', async original => {
  const real = await original()
  return {
    ...real,
    createBoardClient(config) {
      const client = real.createBoardClient(config)
      options.set(client, config)
      return client
    }
  }
})

vi.mock('../src/inspect/server.ts', () => ({
  async startInspector({ client, port, hosts = [] }) {
    const { token, profile } = options.get(client)
    const env = { ...process.env, BOARD_TOKEN: token, BOARD_URL: client.url }
    if (profile) {
      env.BOARD_PROFILE = typeof profile === 'string' ? profile : profile.name
      if (profile.avatar) env.BOARD_AVATAR = profile.avatar
    }
    const args = ['inspect', '--no-open', '--port', String(port)]
    for (const host of hosts) args.push('--allow-host', host)
    const child = spawn(process.env.NATIVE_CLI, args, { env })
    const exited = once(child, 'exit')
    const origin = new Promise((resolve, reject) => {
      let stdout = ''
      child.stdout.on('data', chunk => {
        stdout += chunk
        const match = /http:\/\/127\.0\.0\.1:\d+(?=\s|$)/.exec(stdout)
        if (match) resolve(match[0])
      })
      child.stderr.on('data', chunk => process.stderr.write(chunk))
      child.once('error', reject)
      child.once('exit', code => reject(new Error('Native inspector exited ' + code)))
    })
    const url = await origin
    return { url, board: client.url, close: async () => { child.kill('SIGINT'); await exited } }
  }
}))

// A Fetch handler normally has no transport. Forward its Request over a
// loopback HTTP stream to the mounted Axum handler, retaining the Host header.
import { afterAll } from 'vitest'
import { request } from 'node:http'
import { Readable } from 'node:stream'
const serving = []
afterAll(async () => {
  await Promise.all(serving.map(async child => {
    if (child.exitCode !== null || child.signalCode) return
    const exited = once(child, 'exit')
    child.kill('SIGINT')
    await exited
  }))
})

function through(origin, input) {
  const url = new URL(input.url)
  return new Promise((resolve, reject) => {
    const reader = input.body?.getReader()
    const req = request(origin + url.pathname + url.search, {
      method: input.method, signal: input.signal,
      headers: { host: url.host, ...Object.fromEntries(input.headers) }
    }, async res => {
      if (reader) await reader.cancel().catch(() => {})
      resolve(new Response(Readable.toWeb(res), { status: res.statusCode, headers: res.headers }))
    })
    // The server may answer before EOF. Once a response has arrived, a
    // concurrent write can fail because the server stopped consuming input.
    let replied = false
    req.on('response', () => { replied = true })
    req.on('error', error => {
      if (!replied) reject(error)
    })
    if (!reader) {
      req.end()
      return
    }
    async function pump() {
      while (!req.destroyed && !replied) {
        const { done, value } = await reader.read()
        if (req.destroyed || replied) return
        if (done) {
          req.end()
          break
        }
        // A local socket can buffer many writes before its peer is scheduled.
        // Pace chunks so an early reply can propagate back to the Fetch reader.
        await new Promise(resume => req.write(value, () => setTimeout(resume, 5)))
      }
    }
    pump().catch(reject)
  })
}

vi.mock('../src/inspect/handler.ts', () => ({
  inspector({ board, basePath }) {
    const { token, profile } = options.get(board)
    const env = { ...process.env, BOARD_TOKEN: token, BOARD_URL: board.url, INSPECT_PATH: basePath }
    if (profile) env.BOARD_PROFILE = typeof profile === 'string' ? profile : profile.name
    const child = spawn(process.env.NATIVE_MOUNT, [], { env })
    serving.push(child)
    const ready = new Promise((resolve, reject) => {
      child.stdout.once('data', chunk => resolve(new URL(String(chunk).trim()).origin))
      child.stderr.on('data', chunk => process.stderr.write(chunk))
      child.once('error', reject)
      child.once('exit', code => reject(new Error('Axum example exited ' + code)))
    })
    return async input => through(await ready, input)
  }
}))
