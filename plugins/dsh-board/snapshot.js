// Convert the legacy rs-board API export into DSH storage-domain records.
// This module has no DSH imports so the migration and tests can run in plain Node.

import { BOARD_TABLES } from './native.js'

const array = (value) => (Array.isArray(value) ? value : [])

export function snapshotToTables(snapshot = {}) {
  const messages = {}
  for (const [id, message] of Object.entries(snapshot.messages || {})) {
    messages[String(id)] = message
  }

  const events = {}
  for (const event of array(snapshot.events?.events)) {
    events[String(event.cursor)] = event
  }

  const inbound = {}
  for (const item of array(snapshot.inbox?.items)) {
    const copy = { ...item }
    // The Board UI resolves first/last from the messages table; storing copies
    // here would make old message snapshots win after later edits.
    delete copy.first
    delete copy.last
    inbound[String(item.thread)] = copy
  }

  const schedules = {}
  for (const schedule of array(snapshot.schedules?.schedules)) {
    schedules[String(schedule.id)] = schedule
  }

  const attachments = {}
  for (const [id, file] of Object.entries(snapshot.attachments || {})) {
    const copy = { ...file }
    // These are transport details of the old HTTP API, not stored content.
    delete copy.size
    delete copy.contentDisposition
    attachments[String(id)] = copy
  }

  const ids = Object.keys(messages).map(Number).filter(Number.isFinite)
  const cursors = Object.keys(events).map(Number).filter(Number.isFinite)
  const tables = {
    messages,
    events,
    mirror: {},
    attachments,
    inbox: inbound,
    follows: array(snapshot.follows?.follows),
    schedules,
    watchers: array(snapshot.watchers?.watchers),
    schemas: array(snapshot.schemas?.schemas),
    grants: array(snapshot.grants?.grants),
    members: array(snapshot.members?.members),
    meta: {
      state: {
        seq: cursors.length ? Math.max(...cursors) : 0,
        nextId: (ids.length ? Math.max(...ids) : 0) + 1,
        me: snapshot.me || undefined,
      },
    },
  }

  if (!tables.meta.state.me) delete tables.meta.state.me
  for (const name of BOARD_TABLES) {
    if (!tables[name]) throw new Error(`snapshotToTables: missing table ${name}`)
  }
  return tables
}
