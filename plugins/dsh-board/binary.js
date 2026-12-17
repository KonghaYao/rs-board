// Resolve vb in the DSH host, once per local server start. No install scripts.
import { createHash, randomUUID } from 'node:crypto'
import { existsSync } from 'node:fs'
import { mkdir, readFile, rename, rm, writeFile } from 'node:fs/promises'
import { homedir } from 'node:os'
import { delimiter, join } from 'node:path'
import { inflateRawSync } from 'node:zlib'

const version = 'v0.90.0'
// Pinned SHA256SUMS from the rs-board release and the executable in each ZIP.
const builds = {
  'darwin-arm64': {
    target: 'macos-arm64',
    archive: '157654d0762de83be618789afadcccea17520e7f22bf12e8e29d81b8dea12abb',
    binary: 'c85bd37c838bbc5fd9c4780e0704dd700d2c0d0f68a8c2cb53d02b6f5c0714e6',
  },
  'linux-x64': {
    target: 'linux-amd64',
    archive: 'd8d74d0fe63ffaa467ac309b2413a2499fcc2aaa6defc7c9428784640024d831',
    binary: '72e4ca8d6262eb306a5db15ecbf0b97246ed7100c46565a943768fe147627154',
  },
  'linux-arm64': {
    target: 'linux-arm64',
    archive: '6f5d03ff610d116a33decc1b4c3eeea7bde65d8863e57033674f628c3bb568eb',
    binary: '842df5521c4c25e93651793d72896f32e59d082994216ad237b74bdc748f2ffc',
  },
  'win32-x64': {
    target: 'windows-amd64',
    archive: 'b619fe90a0d9174865464bcceccc65ed204adcc6e972b8e2257afab4de351774',
    binary: '9fa1da5b0c9b879b207d2f0646597cb5eb85dcec799d95c9eada3cc5c672b2a8',
  },
}

function digest(bytes) {
  return createHash('sha256').update(bytes).digest('hex')
}

// The four known release ZIPs start with a deflated vb or vb.exe. Read only
// that entry after matching the whole archive. Never write paths from the ZIP.
function executable(zip, build) {
  if (digest(zip) !== build.archive) throw new Error('ZIP 的 SHA-256 不匹配')
  const start = 30 + zip.readUInt16LE(26) + zip.readUInt16LE(28)
  const bytes = inflateRawSync(zip.subarray(start, start + zip.readUInt32LE(18)))
  if (digest(bytes) !== build.binary) throw new Error('vb 的 SHA-256 不匹配')
  return bytes
}

export async function resolveBinary(dshHome, env, signal, platform = process.platform + '-' + process.arch) {
  if (env.DSH_BOARD_BIN) return env.DSH_BOARD_BIN
  const name = platform.startsWith('win32-') ? 'vb.exe' : 'vb'
  const home = env.USERPROFILE || env.HOME || homedir()
  const mise = env.MISE_DATA_DIR || join(env.XDG_DATA_HOME || join(home, '.local', 'share'), 'mise')
  const dirs = (env.PATH || env.Path || '').split(delimiter).filter(Boolean)
  dirs.push(join(home, '.local', 'bin'), join(mise, 'shims'))
  const local = dirs.map((dir) => join(dir, name)).find(existsSync)
  if (local) return local

  const build = builds[platform]
  if (!build) throw new Error(`没有适用于 ${platform} 的 vb 成品，请设置 DSH_BOARD_BIN 或 BOARD_URL。`)
  const dir = join(dshHome, 'bin', 'rs-board', version, build.target)
  const path = join(dir, name)
  const url = `https://github.com/KonghaYao/rs-board/releases/download/${version}/rs-board-${build.target}.zip`
  try {
    if (existsSync(path) && digest(await readFile(path)) === build.binary) return path
    const response = await fetch(url, { signal: AbortSignal.any([signal, AbortSignal.timeout(120_000)]) })
    if (!response.ok) throw new Error('GitHub HTTP ' + response.status)
    const bytes = executable(Buffer.from(await response.arrayBuffer()), build)
    await mkdir(dir, { recursive: true })
    const temp = path + '.' + randomUUID()
    try {
      await writeFile(temp, bytes, { mode: 0o755 })
      await rename(temp, path)
    } finally {
      await rm(temp, { force: true })
    }
    return path
  } catch (err) {
    throw new Error(
      `安装 vb ${version} 失败（${err.message}）。请重试，或从 ${url} 下载，解压后设置 DSH_BOARD_BIN。`,
    )
  }
}
