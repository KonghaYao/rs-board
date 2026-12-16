// Vitest process bridge. Leave all in-process test code and assertions intact.
// Only replace the process used for "node <upstream CLI> ...args".
const cp = require('node:child_process')
const fs = require('node:fs')
const path = require('node:path')
const paths = new Set(['src/cli/bin.ts', 'dist/cli.mjs'].map(file => path.join(process.env.ORACLE_PACKAGE, file)))
for (const operation of ['spawn','spawnSync']) {
  const spawn = cp[operation]
  cp[operation] = function (file, argv, ...rest) {
    if (file === process.execPath && Array.isArray(argv) && paths.has(argv[0])) {
      const current = globalThis.__vitest_worker__?.current
      const testName = current?.name || ''
      const suite = current?.file?.filepath || globalThis.__vitest_worker__?.filepath || ''
      fs.appendFileSync(process.env.VB_INVOCATIONS, JSON.stringify([path.basename(suite), testName]) + '\n')
      return spawn.call(this, process.env.NATIVE_CLI, argv.slice(1), ...rest)
    }
    return spawn.call(this, file, argv, ...rest)
  }
}
require('node:module').syncBuiltinESMExports()
