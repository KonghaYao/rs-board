#!/usr/bin/env node
// One-time migration from an exported legacy rs-board API snapshot into DSH's
// per-record storage domain. Run this before enabling the native Board, or
// while the Board is stopped. The domain refuses to open mixed old/new files.

import { access, mkdir, readFile, writeFile } from 'node:fs/promises'
import { constants } from 'node:fs'
import { homedir } from 'node:os'
import { join, resolve } from 'node:path'
import { snapshotToTables } from '../snapshot.js'

const ARRAY_COLLECTIONS = new Set(['follows', 'watchers', 'schemas', 'grants'])
const MAP_COLLECTIONS = new Set(['inbox', 'schedules'])

function usage() {
  console.error('Usage: node scripts/import-legacy-snapshot.mjs <snapshot.json> [--storages <dir>]')
  console.error('  Default storages dir: $DSH_HOME/storages, else ~/.dsh/storages')
}

const args = process.argv.slice(2)
const snapshotPath = args[0]
let storageRoot = process.env.DSH_HOME
  ? join(process.env.DSH_HOME, 'storages')
  : join(homedir(), '.dsh', 'storages')
for (let index = 1; index < args.length; index += 1) {
  if (args[index] === '--storages' && args[index + 1]) {
    storageRoot = resolve(args[index + 1])
    index += 1
  } else if (args[index] === '--help' || args[index] === '-h') {
    usage()
    process.exit(0)
  } else {
    usage()
    process.exit(2)
  }
}
if (!snapshotPath) {
  usage()
  process.exit(2)
}

const domainDir = join(resolve(storageRoot), 'dsh_board')
try {
  await access(join(domainDir, 'meta', 'state.json'), constants.F_OK)
  console.error(`Refusing to overwrite an existing Board domain: ${join(domainDir, 'meta', 'state.json')}`)
  process.exit(1)
} catch {
  // New domain: expected for the one-time migration.
}

const snapshot = JSON.parse(await readFile(resolve(snapshotPath), 'utf8'))
const tables = snapshotToTables(snapshot)
let count = 0

for (const [table, records] of Object.entries(tables)) {
  await mkdir(join(domainDir, table), { recursive: true, mode: 0o700 })
  const entries = ARRAY_COLLECTIONS.has(table) || MAP_COLLECTIONS.has(table) ? { all: records } : records
  for (const [key, record] of Object.entries(entries)) {
    const file = join(domainDir, table, `${key}.json`)
    await writeFile(file, JSON.stringify({ version: 1, record }, null, 2) + '\n', { mode: 0o600 })
    count += 1
  }
}

console.log(`Migrated ${count} records into ${domainDir}`)
console.log('Start or restart DSH, then let the native Board backfill current sessions.')
