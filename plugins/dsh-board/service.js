import { spawn } from 'node:child_process'
import { connect } from 'node:net'
import { homedir } from 'node:os'
import { join, resolve } from 'node:path'
import { resolveBinary } from './binary.js'
import { setTimeout as delay } from 'node:timers/promises'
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
      stdio: 'ignore',
      env: options,
    })
    owned = child
    const terminate = () => child.kill()
    process.once('exit', terminate)
    let failure
    child.once('error', (error) => {
      failure = error
    })
    child.once('close', () => {
      process.off('exit', terminate)
      if (owned === child) owned = undefined
    })
    for (let i = 0; i < 100; i++) {
      await delay(50)
      if (closed) throw new Error('Board 已停止')
      if (failure?.code === 'ENOENT') throw new Error('找不到 vb，请检查 DSH_BOARD_BIN 的路径。')
      if (failure?.code === 'EACCES') throw new Error('vb 没有执行权限，请检查文件权限或设置 DSH_BOARD_BIN。')
      if (await listening()) return
      if (failure || child.exitCode !== null || child.signalCode) break
    }
    child.kill()
    throw new Error('vb 启动失败，请检查二进制平台、数据目录和 4100 端口。')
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
