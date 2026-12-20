import test from 'node:test'
import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { snapshotToTables } from '../snapshot.js'

const hello = {
  id: '1',
  channel: 'general',
  text: 'hello',
  thread: 't1',
  re: null,
  createdAt: '2026-12-18T06:00:00.000Z',
  labels: {},
}

const snapshot = {
  me: {
    actor: 'local:user:u',
    principal: 'local:user:u',
    kind: 'person',
    handle: 'u',
    name: 'u',
  },
  messages: { 1: hello, 2: { ...hello, id: '2', text: 'reply', re: '1' } },
  events: {
    events: [
      { cursor: '1', type: 'message.posted', createdAt: hello.createdAt, message: hello },
      { cursor: '3', type: 'message.posted' },
    ],
  },
  inbox: {
    items: [
      {
        reader: 'local:user:u',
        thread: '1',
        first: hello,
        last: hello,
        unread: 1,
        reasons: ['added'],
      },
    ],
  },
  follows: { follows: [{ channel: 'general', at: hello.createdAt, by: 'asked' }] },
  schedules: { schedules: [{ id: 's1', channel: 'general', text: 'later', state: 'pending' }] },
  watchers: { watchers: [{ hash: 'abc' }] },
  schemas: { schemas: [{ id: 'x@1', name: 'X', version: 1 }] },
  grants: { grants: [{ id: 'g1', principals: [{ kind: 'all-users' }], can: {} }] },
  attachments: {
    a1: {
      data: 'aGVsbG8=',
      type: 'text/plain',
      name: 'a.txt',
      size: 5,
      contentDisposition: 'attachment; filename="a.txt"',
    },
  },
}

test('legacy snapshot converts into DSH table records', () => {
  const tables = snapshotToTables(snapshot)
  assert.deepEqual(Object.keys(tables.messages), ['1', '2'])
  assert.deepEqual(Object.keys(tables.events), ['1', '3'])
  assert.deepEqual(Object.keys(tables.inbox), ['1'])
  assert.equal(tables.inbox['1'].first, undefined)
  assert.equal(tables.inbox['1'].last, undefined)
  assert.equal(tables.inbox['1'].unread, 1)
  assert.deepEqual(Object.keys(tables.schedules), ['s1'])
  assert.deepEqual(tables.attachments.a1, { data: 'aGVsbG8=', type: 'text/plain', name: 'a.txt' })
  assert.equal(tables.follows.length, 1)
  assert.equal(tables.schemas.length, 1)
  assert.equal(tables.grants.length, 1)
  assert.equal(tables.meta.state.seq, 3)
  assert.equal(tables.meta.state.nextId, 3)
  assert.equal(tables.meta.state.me.name, 'u')
  assert.deepEqual(tables.mirror, {})
})

test('the legacy import script writes per-record DSH documents', () => {
  const dir = mkdtempSync(join(tmpdir(), 'dsh-board-migration-'))
  const snapshotFile = join(dir, 'snapshot.json')
  writeFileSync(snapshotFile, JSON.stringify(snapshot))
  const storages = join(dir, 'storages')
  const script = fileURLToPath(new URL('../scripts/import-legacy-snapshot.mjs', import.meta.url))
  const output = execFileSync(process.execPath, [script, snapshotFile, '--storages', storages], {
    encoding: 'utf8',
  })
  assert.match(output, /Migrated 12 records/)
  const message = JSON.parse(readFileSync(join(storages, 'dsh_board', 'messages', '1.json'), 'utf8'))
  assert.equal(message.version, 1)
  assert.equal(message.record.text, 'hello')
  const follows = JSON.parse(readFileSync(join(storages, 'dsh_board', 'follows', 'all.json'), 'utf8'))
  assert.equal(follows.version, 1)
  assert.equal(follows.record[0].channel, 'general')
  const inbox = JSON.parse(readFileSync(join(storages, 'dsh_board', 'inbox', 'all.json'), 'utf8'))
  assert.equal(inbox.record['1'].unread, 1)
  const schedules = JSON.parse(readFileSync(join(storages, 'dsh_board', 'schedules', 'all.json'), 'utf8'))
  assert.equal(schedules.record.s1.channel, 'general')
  const state = JSON.parse(readFileSync(join(storages, 'dsh_board', 'meta', 'state.json'), 'utf8'))
  assert.equal(state.record.seq, 3)
})

test('the legacy import script refuses a partially existing Board domain', () => {
  const dir = mkdtempSync(join(tmpdir(), 'dsh-board-migration-partial-'))
  const snapshotFile = join(dir, 'snapshot.json')
  writeFileSync(snapshotFile, JSON.stringify(snapshot))
  const storages = join(dir, 'storages')
  mkdirSync(join(storages, 'dsh_board', 'messages'), { recursive: true })
  writeFileSync(join(storages, 'dsh_board', 'messages', 'orphan.json'), '{}\n')
  const script = fileURLToPath(new URL('../scripts/import-legacy-snapshot.mjs', import.meta.url))
  const result = spawnSync(process.execPath, [script, snapshotFile, '--storages', storages], {
    encoding: 'utf8',
  })
  assert.notEqual(result.status, 0)
  assert.match(result.stderr, /Refusing to overwrite an existing Board domain/)
  assert.equal(readdirSync(join(storages, 'dsh_board', 'messages')).length, 1)
})
