// The durable shape of the DSH-native Board. The store's records are intentionally
// permissive at the edge: the Board's messages grew over time, and the migration
// keeps old fields so the UI can still render them.

import { defineDomain, domainTable } from '@deepseek-ai/dsh-storage-domain'
import { z } from 'zod'

const unknownRecord = z.record(z.string(), z.unknown())
const looseObject = z.looseObject({})

const message = z.looseObject({
  id: z.string(),
  channel: z.string(),
  text: z.string(),
  thread: z.string(),
  createdAt: z.string(),
  re: z.string().nullable().optional(),
  replyTo: z.string().nullable().optional(),
  labels: unknownRecord.optional(),
  by: looseObject.optional(),
  author: looseObject.optional(),
  attachments: z.array(z.unknown()).optional(),
  blocks: z.array(z.unknown()).optional(),
  links: z.array(z.unknown()).optional(),
  task: z.unknown().optional(),
})

const event = z.looseObject({
  cursor: z.string(),
  type: z.string(),
  createdAt: z.string().optional(),
  payload: unknownRecord.optional(),
  message: looseObject.optional(),
  actor: looseObject.optional(),
})

const inboxItem = z.looseObject({
  reader: z.string().optional(),
  thread: z.string(),
  message: z.unknown().optional(),
  reasons: z.array(z.string()).optional(),
  unread: z.number().optional(),
  unreadFrom: z.unknown().optional(),
  unreadTask: z.unknown().optional(),
  snoozed: z.string().nullable().optional(),
  at: z.string().optional(),
  version: z.number().optional(),
})

const follow = z.looseObject({
  channel: z.string().optional(),
  thread: z.string().optional(),
  at: z.string().optional(),
  by: z.string().optional(),
})

const schedule = z.looseObject({
  id: z.string().optional(),
  channel: z.string(),
  re: z.string().nullable().optional(),
  thread: z.string().nullable().optional(),
  text: z.string().optional(),
  labels: unknownRecord.optional(),
  first: z.string().nullable().optional(),
  every: z.number().nullable().optional(),
  until: z.string().nullable().optional(),
  times: z.number().nullable().optional(),
  sent: z.number().optional(),
  next: z.string().nullable().optional(),
  last: z.string().nullable().optional(),
  state: z.string().optional(),
  canceled: z.unknown().optional(),
  by: looseObject.optional(),
  author: looseObject.optional(),
})

const watcher = z.looseObject({
  owner: z.string().optional(),
  url: z.string().nullable().optional(),
  watch: unknownRecord.optional(),
  sync: z.array(z.unknown()).optional(),
  hash: z.string().optional(),
})

const schemaItem = z.looseObject({
  id: z.string().optional(),
  name: z.string().optional(),
  version: z.number().optional(),
  description: z.string().optional(),
  schema: looseObject.optional(),
  builtIn: z.boolean().optional(),
})

const grant = z.looseObject({
  id: z.string().optional(),
  principals: z.array(looseObject).optional(),
  can: unknownRecord.optional(),
  by: z.unknown().optional(),
  at: z.unknown().optional(),
  capped: z.boolean().optional(),
})

const me = z.looseObject({
  actor: z.string(),
  principal: z.string(),
  kind: z.string().optional(),
  handle: z.string().optional(),
  name: z.string().optional(),
  avatar: z.string().nullable().optional(),
  profile: z.string().nullable().optional(),
  expiresAt: z.string().optional(),
  can: unknownRecord.optional(),
})

const state = z.looseObject({
  seq: z.number(),
  nextId: z.number(),
  me,
})


const member = z.looseObject({
  handle: z.string(),
  name: z.string().optional(),
  role: z.string().nullable().optional(),
  instructions: z.string().optional(),
  agentPreset: z.string().nullable().optional(),
  agentOptions: looseObject.nullable().optional(),
  sessionId: z.string().nullable().optional(),
  source: z.string().optional(),
  createdAt: z.string().optional(),
  updatedAt: z.string().optional(),
  createdBy: z.unknown().optional(),
})

const attachment = z.looseObject({
  data: z.string(),
  type: z.string(),
  name: z.string(),
})

export const boardDomain = defineDomain({
  name: 'dsh_board',
  version: 1,
  layout: 'per-record',
  invalidRecords: 'backup-and-skip',
  tables: {
    messages: domainTable(message),
    events: domainTable(event),
    mirror: domainTable(z.string()),
    attachments: domainTable(attachment),
    inbox: domainTable(z.record(z.string(), inboxItem)),
    follows: domainTable(z.array(follow)),
    schedules: domainTable(z.record(z.string(), schedule)),
    watchers: domainTable(z.array(watcher)),
    schemas: domainTable(z.array(schemaItem)),
    grants: domainTable(z.array(grant)),
    members: domainTable(z.array(member)),
    meta: domainTable(state),
  },
})
