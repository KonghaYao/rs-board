// DSH-native Board store. No HTTP board, no VB binary, no API URL.
// The store is a thin, testable layer over the DSH storage-domain tables.

import { randomUUID as nodeRandomUUID } from 'node:crypto'
import { basename } from 'node:path'
import { userInfo } from 'node:os'

export const BOARD_TABLES = [
  'messages',
  'events',
  'mirror',
  'attachments',
  'inbox',
  'follows',
  'schedules',
  'watchers',
  'schemas',
  'grants',
  'members',
  'meta',
]

const COLLECTION_TABLES = [
  ['inbox', () => ({})],
  ['follows', () => []],
  ['schedules', () => ({})],
  ['watchers', () => []],
  ['schemas', () => []],
  ['grants', () => []],
  ['members', () => []],
]

const MAX_TEXT = 10_000
const MAX_TITLE = 120
const LEASE_MS = 15 * 60_000
const OPEN_STATES = new Set(['ready', 'waiting', 'claimed', 'blocked'])
const TERMINAL_STATES = new Set(['completed', 'failed', 'canceled'])
const TASK_STATES = new Set(['ready', 'waiting', 'claimed', 'blocked', 'completed', 'failed', 'canceled'])
const TASK_STATUS_ORDER = ['ready', 'waiting', 'claimed', 'blocked', 'completed', 'failed', 'canceled']
const TASK_STATUS_RANK = new Map(TASK_STATUS_ORDER.map((status, index) => [status, index]))
const SESSION_STATUS_RANK = 7
const MESSAGE_STATUS_RANK = 8

const ISO = (value) => new Date(value).toISOString()
const array = (value) => (Array.isArray(value) ? value : [])
const object = (value) => (value && typeof value === 'object' && !Array.isArray(value) ? value : {})
const cleanTitle = (value) =>
  typeof value === 'string' ? value.replace(/\s+/g, ' ').trim().slice(0, MAX_TITLE) : ''
const cleanChannel = (value) => (typeof value === 'string' ? value.trim().replace(/^#\s*/, '') : '')
const cleanText = (value) => (typeof value === 'string' ? value : '')
const compareTime = (a, b) => Date.parse(a) - Date.parse(b)
const normalizeSort = (view, sort) => {
  const value = String(sort || '')
  if (value === 'status' || value === 'status-desc') return value
  if (value === 'time' || value === 'latest') return 'time'
  return view === 'tasks' ? 'status' : 'time'
}
const rowRoot = (row) => row.first || row.message
const rowActivity = (row) => row.last?.createdAt || rowRoot(row)?.createdAt || ''
const statusRank = (message) => {
  if (message?.task) return TASK_STATUS_RANK.get(message.task.state) ?? 97
  return message?.labels?.kind === 'dsh-session' ? SESSION_STATUS_RANK : MESSAGE_STATUS_RANK
}
const sortBoardRows = (rows, view, sort) => {
  const effective = normalizeSort(view, sort)
  const statusMode = effective === 'status' || effective === 'status-desc'
  const direction = effective === 'status-desc' ? -1 : 1
  rows.sort((a, b) => {
    const aRoot = rowRoot(a)
    const bRoot = rowRoot(b)
    if (statusMode) {
      // Non-task threads stay last in both status directions: sorting is for
      // grouping task states, not for mixing ordinary messages into them.
      if (Boolean(aRoot?.task) !== Boolean(bRoot?.task)) return aRoot?.task ? -1 : 1
      if (aRoot?.task && bRoot?.task) {
        const byStatus = (statusRank(aRoot) - statusRank(bRoot)) * direction
        if (byStatus) return byStatus
      } else if (!aRoot?.task && !bRoot?.task) {
        const byKind = statusRank(aRoot) - statusRank(bRoot)
        if (byKind) return byKind
      }
    }
    if (view === 'inbox') {
      return Date.parse(b.at || 0) - Date.parse(a.at || 0) || String(b.thread || '').localeCompare(String(a.thread || ''))
    }
    if (view === 'tasks') {
      return Number(b.message?.id || 0) - Number(a.message?.id || 0)
    }
    return (
      compareTime(rowActivity(b), rowActivity(a)) ||
      Number(b.message?.id || b.first?.id || 0) - Number(a.message?.id || a.first?.id || 0)
    )
  })
  return rows
}

export function defaultMe(username = defaultUsername()) {
  const principal = `local:user:${username}`
  return {
    actor: principal,
    principal,
    kind: 'person',
    handle: username,
    name: username,
    avatar: null,
    profile: null,
    can: { '*': ['read', 'post', 'react', 'label', 'sync', 'manage'] },
  }
}

function defaultUsername() {
  try {
    return userInfo().username || process.env.USER || process.env.USERNAME || 'dsh'
  } catch {
    return process.env.USER || process.env.USERNAME || 'dsh'
  }
}

export function channelForCwd(cwd) {
  const name = typeof cwd === 'string' && cwd.trim() ? basename(cwd.trim()) : ''
  return name ? `dsh/${name.replace(/\s+/g, '-')}` : 'dsh'
}

export function textOfContent(content) {
  return array(content)
    .filter((block) => block && block.type === 'text' && typeof block.text === 'string')
    .map((block) => block.text)
    .join('\n')
    .trim()
}

export function boardTaskPrompt(message, member = {}) {
  const task = message?.task || {}
  const id = message?.id ?? task.id ?? ''
  const handle = member.handle || 'agent'
  const name = member.name || handle
  return [
    `你是 Board 成员「${name}」（DSH agent 名：${handle}）。`,
    member.role ? `角色：${member.role}` : '',
    member.instructions ? `成员说明：\n${member.instructions}` : '',
    '',
    `Board 任务 #${id} 已指派给你。`,
    `任务内容：${message?.text || ''}`,
    '',
    '请使用 Board 工具执行：',
    `1. 先调用 board_task({ action: "claim", id: "${id}" })，不要传 as；Board 会按你的 DSH agent 名识别。`,
    '2. 完成工作后调用 board_task({ action: "complete", id: "...", result: "..." })。',
    '3. 如果不能完成，使用 block 说明原因，不要把任务转交其他成员。',
  ]
    .filter(Boolean)
    .join('\n')
}

export function parseDuration(value, now = Date.now()) {
  if (typeof value !== 'string' || !value.trim()) return null
  const text = value.trim()
  const instant = Date.parse(text)
  if (Number.isFinite(instant)) return new Date(instant).toISOString()
  const match = /^(\d+(?:\.\d+)?)\s*(ms|s|m|h|d|w)$/i.exec(text)
  if (!match) return null
  const factor = { ms: 1, s: 1_000, m: 60_000, h: 3_600_000, d: 86_400_000, w: 604_800_000 }[
    match[2].toLowerCase()
  ]
  return new Date(now + Number(match[1]) * factor).toISOString()
}

export function createBoardStore({
  tables,
  me = defaultMe(),
  now = () => new Date(),
  uuid = () => nodeRandomUUID(),
}) {
  if (!tables) throw new Error('createBoardStore: tables are required')
  for (const name of BOARD_TABLES) {
    if (!tables[name]) throw new Error(`createBoardStore: missing table ${name}`)
  }

  const t = tables
  let state
  let queue = Promise.resolve()

  const enqueue = (fn) => {
    const run = queue.then(fn, fn)
    queue = run.then(
      () => undefined,
      () => undefined,
    )
    return run
  }
  const nowIso = () => ISO(now())
  const currentMs = () => {
    const value = now()
    return value instanceof Date ? value.getTime() : new Date(value).getTime()
  }
  const nextMessageId = () => {
    const id = String(state.nextId)
    state.nextId += 1
    return id
  }
  const nextEventCursor = () => {
    state.seq += 1
    return String(state.seq)
  }
  const saveState = () => t.meta.put('state', state)
  const collection = (name) => t[name].get('all')
  const saveCollection = (name, value) => t[name].put('all', value)

  function cleanMemberHandle(value) {
    const handle = String(value || '').trim().toLowerCase()
    if (!/^[a-z][a-z0-9-]{0,31}$/.test(handle)) {
      throw new Error('成员句柄需为 1-32 位小写字母/数字/中划线，且以字母开头')
    }
    return handle
  }

  function cleanAgentOptions(value) {
    if (!value || typeof value !== 'object' || Array.isArray(value)) return null
    const out = {}
    for (const key of ['provider', 'model', 'reasoningEffort']) {
      if (typeof value[key] === 'string' && value[key].trim()) out[key] = value[key].trim()
    }
    if (Number.isFinite(value.maxTokens) && value.maxTokens > 0) out.maxTokens = Math.floor(value.maxTokens)
    return Object.keys(out).length ? out : null
  }

  function memberList() {
    return array(collection('members'))
      .filter((member) => member && typeof member.handle === 'string')
      .sort((a, b) => String(a.name || a.handle).localeCompare(String(b.name || b.handle), 'zh-CN') || a.handle.localeCompare(b.handle))
  }

  function memberByHandle(value) {
    const handle = String(value || '').trim().toLowerCase()
    return memberList().find((member) => member.handle === handle) || null
  }

  function memberActorId(handle) {
    return `${state.me.principal}+${handle}`
  }

  function actorFor(profile) {
    const name = typeof profile === 'string' ? profile.trim() : ''
    const principal = state.me.principal
    if (!name) {
      return {
        by: { actor: principal, principal, profile: null },
        author: {
          kind: 'person',
          handle: state.me.handle,
          name: state.me.name,
          avatar: null,
          verified: true,
        },
        eventActor: {
          id: principal,
          kind: 'person',
          handle: state.me.handle,
          name: state.me.name,
          avatar: null,
          verified: true,
        },
      }
    }
    const display = name === 'dsh' ? 'DSH' : name
    const id = `${principal}+${name}`
    return {
      by: { actor: id, principal, profile: name },
      author: {
        kind: 'agent',
        handle: `${state.me.handle}/${name}`,
        name: display,
        avatar: null,
        via: { name: state.me.handle, environment: null },
        verified: true,
      },
      eventActor: {
        id,
        kind: 'agent',
        handle: `${state.me.handle}/${name}`,
        name: display,
        avatar: null,
        via: { name: state.me.handle, environment: null },
        verified: true,
      },
    }
  }

  function makeMessage({
    id,
    channel,
    text,
    re = null,
    replyTo = null,
    thread,
    labels = {},
    by,
    author,
    createdAt,
    origin = null,
    task,
    attachments = [],
    blocks = [],
  }) {
    const numeric = /^\d+$/.test(String(id)) ? Number(id) : null
    return {
      channel,
      text,
      re,
      replyTo,
      thread,
      labels,
      reactions: {},
      by,
      noSync: false,
      origin,
      from: null,
      createdAt,
      editedAt: null,
      deleted: false,
      undelivered: {},
      attachments,
      links: [],
      blocks,
      id: String(id),
      version: numeric || 1,
      revision: numeric || 1,
      author,
      ...(task ? { task } : {}),
    }
  }

  async function pushEvent(type, payload, actor, message, createdAt = nowIso()) {
    const cursor = nextEventCursor()
    const event = {
      cursor,
      type,
      createdAt,
      payload,
      ...(actor ? { actor } : {}),
      ...(message ? { message } : {}),
    }
    await t.events.put(cursor, event)
    return event
  }

  function messageById(id) {
    const key = String(id ?? '')
    if (!/^[A-Za-z0-9_-]+$/.test(key)) throw new Error('无效的消息 ID')
    const message = t.messages.get(key)
    if (!message) throw new Error(`消息 ${key} 不存在`)
    return message
  }

  function rootOf(message) {
    if (!message.re) return message
    const parent = t.messages.get(String(message.re))
    return parent || message
  }

  function threadMessages(root) {
    return [...t.messages.entries()]
      .map(([, message]) => message)
      .filter((message) => message.thread === root.thread)
      .sort((a, b) => {
        if (a.id === root.id) return -1
        if (b.id === root.id) return 1
        const time = compareTime(a.createdAt, b.createdAt)
        return time || Number(a.id) - Number(b.id)
      })
  }

  function summary(root) {
    const messages = threadMessages(root)
    const replies = messages.filter((m) => m.id !== root.id && !m.deleted)
    return {
      message: root,
      replies: replies.length,
      last: replies.at(-1) || null,
    }
  }

  function claimExpired(task, at = currentMs()) {
    return (
      task?.state === 'claimed' &&
      Boolean(task.claim?.until) &&
      Date.parse(task.claim.until) <= at
    )
  }

  function effectiveTaskMessage(message) {
    if (!claimExpired(message?.task)) return message
    return {
      ...message,
      task: { ...message.task, state: 'ready', claim: null, dispatch: null },
      labels: { ...object(message.labels), 'board.task': 'ready' },
    }
  }

  function addTasksNeedsState(task, needs) {
    task.needs = needs
    if (TERMINAL_STATES.has(task.state) || task.state === 'blocked') return task.state
    if (task.state === 'claimed') return task.state
    const waiting = needs.some((id) => {
      const target = t.messages.get(String(id))
      return !target?.task || target.task.state !== 'completed'
    })
    task.state = waiting ? 'waiting' : 'ready'
    return task.state
  }

  function taskMessage(id) {
    const message = messageById(id)
    const root = rootOf(message)
    if (!root.task) throw new Error(`消息 ${root.id} 不是任务`)
    return root
  }

  function writeTaskState(message, task, stateName) {
    task.state = stateName
    message.task = task
    message.labels = { ...object(message.labels), 'board.task': stateName }
    message.version = (Number(message.version) || 0) + 1
    message.revision = (Number(message.revision) || 0) + 1
  }

  function followMatches(follow, root) {
    return (
      follow?.thread === root.id ||
      (typeof follow?.channel === 'string' &&
        (root.channel === follow.channel || root.channel.startsWith(`${follow.channel}/`)))
    )
  }

  function inboxItems() {
    return object(collection('inbox'))
  }

  function lastVisibleMessage(root) {
    const messages = threadMessages(root).filter((message) => !message.deleted)
    return messages.at(-1) || root
  }

  async function updateInbox(root, { unread = 0, reasons = [], snoozed } = {}) {
    const items = inboxItems()
    const existing = items[root.id]
    const now = nowIso()
    const item = {
      reader: state.me.principal,
      thread: root.id,
      message: null,
      reasons: [...new Set([...(existing?.reasons || []), ...reasons])],
      unread: Math.max(0, (existing?.unread || 0) + unread),
      unreadFrom: existing?.unreadFrom || null,
      unreadTask: existing?.unreadTask || null,
      snoozed: snoozed !== undefined ? snoozed : existing?.snoozed || null,
      at: now,
      version: (existing?.version || 0) + 1,
    }
    items[root.id] = item
    await saveCollection('inbox', items)
  }

  async function notifyInbox(message) {
    const root = rootOf(message)
    const items = inboxItems()
    const follows = array(collection('follows'))
    const self = message.by?.actor === state.me.actor
    const followed = follows.some((follow) => followMatches(follow, root))
    const hasItem = !!items[root.id]
    if (!hasItem && !followed) return
    const unread = self ? 0 : 1
    await updateInbox(root, {
      unread,
      reasons: root.task ? ['task'] : followed ? ['channel'] : ['thread'],
    })
  }

  function actorList() {
    const me = state.me
    const actors = new Map()
    const add = (id, kind, handle, name, avatar, via) => {
      if (!id) return
      if (!actors.has(id)) {
        actors.set(id, {
          id,
          kind,
          handle,
          name,
          avatar: avatar ?? null,
          ...(via ? { via } : {}),
          verified: true,
        })
      }
    }
    add(me.actor, me.kind, me.handle, me.name, me.avatar)
    const addAssigned = (id) => {
      if (typeof id !== 'string' || !id.startsWith(`${me.principal}+`)) return
      const profile = id.slice(me.principal.length + 1)
      if (!profile) return
      const context = actorFor(profile)
      add(id, context.author.kind, context.author.handle, context.author.name, context.author.avatar, context.author.via)
    }
    for (const [, message] of t.messages.entries()) {
      const author = message.author || {}
      const by = message.by || {}
      const id = by.actor || (author.kind === 'person' ? by.principal : null)
      if (id) add(id, author.kind || 'agent', author.handle, author.name, author.avatar, author.via)
      if (message.task) {
        addAssigned(message.task.for)
        addAssigned(message.task.claim?.actor)
      }
    }
    return [...actors.values()].sort((a, b) =>
      (a.name || '').localeCompare(b.name || '', 'zh-CN') || (a.handle || '').localeCompare(b.handle || ''),
    )
  }

  function channelList() {
    const channels = new Map()
    for (const [, message] of t.messages.entries()) {
      if (!message.channel) continue
      const row = channels.get(message.channel) || { path: message.channel, threads: new Set(), messages: 0 }
      row.threads.add(message.thread)
      row.messages += 1
      channels.set(message.channel, row)
    }
    return [...channels.values()]
      .map((row) => ({ path: row.path, threads: row.threads.size, messages: row.messages }))
      .sort((a, b) => a.path.localeCompare(b.path))
  }

  return {
    async init() {
      const existing = t.meta.get('state')
      if (!existing) {
        state = { seq: 0, nextId: 1, me: { ...me } }
        await t.meta.put('state', state)
      } else {
        state = {
          ...existing,
          seq: Number(existing.seq) || 0,
          nextId: Number(existing.nextId) || 1,
          me: existing.me || { ...me },
        }
        if (!existing.me) await t.meta.put('state', state)
      }
      for (const [name, fallback] of COLLECTION_TABLES) {
        if (t[name].get('all') === undefined) await t[name].put('all', fallback())
      }
      if (!state.membersSeeded) {
        if (memberList().length === 0) {
          const prefix = `${state.me.principal}+`
          const seeded = []
          for (const actor of actorList()) {
            if (actor.kind !== 'agent' || !actor.id?.startsWith(prefix)) continue
            const handle = actor.id.slice(prefix.length)
            if (!/^[a-z][a-z0-9-]{0,31}$/.test(handle)) continue
            seeded.push({
              handle,
              name: actor.name || handle,
              role: handle,
              instructions: '',
              agentPreset: null,
              agentOptions: null,
              sessionId: null,
              source: 'seed',
              createdAt: nowIso(),
              updatedAt: nowIso(),
              createdBy: actor,
            })
          }
          await t.members.put('all', seeded)
        }
        state.membersSeeded = true
        await t.meta.put('state', state)
      }
    },

    async postMessage({
      channel,
      text,
      replyTo,
      labels,
      as,
      createdAt,
      origin = null,
      notify = true,
      blocks = [],
      attachments = [],
    }) {
      return enqueue(async () => {
        const body = cleanText(text)
        if (!body.trim()) throw new Error('消息内容不能为空')
        if (body.length > MAX_TEXT) throw new Error('消息内容太长')
        const context = actorFor(as)
        let root
        let thread
        let replyToId = null
        let ch
        if (replyTo !== undefined && replyTo !== null && replyTo !== '') {
          const target = messageById(replyTo)
          root = rootOf(target)
          thread = root.thread
          ch = root.channel
          replyToId = target.id === root.id ? null : target.id
        } else {
          ch = cleanChannel(channel)
          if (!ch) throw new Error('频道不能为空')
          thread = uuid()
        }
        const id = nextMessageId()
        const message = makeMessage({
          id,
          channel: ch,
          text: body,
          re: root ? root.id : null,
          replyTo: replyToId,
          thread,
          labels: object(labels),
          by: context.by,
          author: context.author,
          createdAt: createdAt || nowIso(),
          origin,
          attachments,
          blocks,
        })
        await t.messages.put(message.id, message)
        if (notify) await notifyInbox(message)
        await pushEvent(
          'message.posted',
          {
            from: message.from,
            channel: message.channel,
            text: message.text,
            re: message.re,
            replyTo: message.replyTo,
            thread: message.thread,
            labels: message.labels,
            noSync: message.noSync,
            by: message.by,
            origin: message.origin,
          },
          context.eventActor,
          message,
          message.createdAt,
        )
        await saveState()
        return message
      })
    },

    async createTask({ channel, text, as, tags, needs = [], assignee, notify = true, createdAt }) {
      return enqueue(async () => {
        const body = cleanText(text)
        if (!body.trim()) throw new Error('任务内容不能为空')
        const ch = cleanChannel(channel)
        if (!ch) throw new Error('任务频道不能为空')
        const context = actorFor(as)
        const assigned = typeof assignee === 'string' ? assignee.trim().toLowerCase() : ''
        if (assigned && !memberByHandle(assigned)) {
          throw new Error(`成员 ${assigned} 不存在，请先用 board_member 创建`)
        }
        const assigneeContext = assigned ? actorFor(assigned) : null
        const id = nextMessageId()
        const task = {
          state: 'ready',
          owner: state.me.principal,
          by: context.by.actor,
          for: assigneeContext ? assigneeContext.by.actor : null,
          assignedBy: context.eventActor,
          needs: [...needs],
          needsBy: null,
          epoch: 0,
          claim: null,
          blocked: null,
          result: null,
          reason: null,
          dispatch: null,
        }
        addTasksNeedsState(task, needs)
        const message = makeMessage({
          id,
          channel: ch,
          text: body,
          thread: uuid(),
          labels: { ...object(tags), 'board.task': task.state },
          by: context.by,
          author: context.author,
          createdAt: createdAt || nowIso(),
          task,
        })
        await t.messages.put(message.id, message)
        if (notify) {
          await updateInbox(message, { unread: 0, reasons: ['task'] })
          await notifyInbox(message)
        }
        await pushEvent(
          'task.created',
          { task: task.state, by: message.by, labels: message.labels },
          context.eventActor,
          message,
          message.createdAt,
        )
        await saveState()
        return message
      })
    },

    async taskAction({ action, id, as, result, reason, needs }) {
      return enqueue(async () => {
        const message = taskMessage(id)
        const task = { ...message.task }
        const context = actorFor(as)
        const actorId = context.by.actor
        let previous = task.state
        if (claimExpired(task)) {
          task.claim = null
          task.dispatch = null
          writeTaskState(message, task, 'ready')
          await t.messages.put(message.id, message)
          await pushEvent('task.expired', { epoch: task.epoch }, context.eventActor, message)
          await saveState()
          previous = 'ready'
        }
        switch (action) {
          case 'claim': {
            if (task.state !== 'ready') throw new Error(`任务状态 ${task.state} 不能认领`)
            if (task.for && task.for !== actorId) {
              throw new Error(`任务已指派给 ${String(task.for).split('+').pop()}`)
            }
            task.claim = { actor: actorId, until: ISO(currentMs() + LEASE_MS) }
            writeTaskState(message, task, 'claimed')
            await pushEvent('task.claimed', { by: task.claim }, context.eventActor, message)
            break
          }
          case 'complete': {
            if (task.state !== 'claimed' || task.claim?.actor !== actorId) {
              throw new Error('只有认领者可以完成任务')
            }
            task.result = cleanText(result) || null
            task.claim = null
            writeTaskState(message, task, 'completed')
            await pushEvent('task.completed', { result: task.result }, context.eventActor, message)
            for (const [, candidate] of t.messages.entries()) {
              if (!candidate.task || candidate.id === message.id) continue
              if (!array(candidate.task.needs).includes(message.id)) continue
              const copy = { ...candidate.task }
              const next = addTasksNeedsState(copy, array(copy.needs))
              if (candidate.task.state === 'waiting' && next === 'ready') {
                writeTaskState(candidate, copy, next)
                await t.messages.put(candidate.id, candidate)
                await pushEvent('task.ready', { needs: copy.needs }, context.eventActor, candidate)
              }
            }
            break
          }
          case 'block': {
            if (task.state === 'completed' || task.state === 'canceled') throw new Error('任务已结束')
            task.blocked = { kind: null, reason: cleanText(reason) || null }
            task.claim = null
            writeTaskState(message, task, 'blocked')
            await pushEvent('task.blocked', { reason: task.blocked.reason }, context.eventActor, message)
            break
          }
          case 'cancel': {
            if (task.state === 'completed') throw new Error('完成的任务不能取消')
            task.reason = cleanText(reason) || null
            task.claim = null
            task.blocked = null
            writeTaskState(message, task, 'canceled')
            await pushEvent('task.canceled', { reason: task.reason }, context.eventActor, message)
            break
          }
          case 'release': {
            if (task.state !== 'claimed' || task.claim?.actor !== actorId) throw new Error('只有认领者可以释放')
            task.claim = null
            task.dispatch = null
            writeTaskState(message, task, 'ready')
            await pushEvent('task.released', {}, context.eventActor, message)
            break
          }
          case 'needs': {
            if (task.state === 'completed' || task.state === 'canceled') throw new Error('任务已结束')
            const next = array(needs)
            const stateName = addTasksNeedsState(task, next)
            task.state = stateName
            task.dispatch = null
            writeTaskState(message, task, stateName)
            await pushEvent('task.needs_changed', { needs: next }, context.eventActor, message)
            break
          }
          default:
            throw new Error(`未知任务动作：${action}`)
        }
        await t.messages.put(message.id, message)
        await saveState()
        return { message, task, previous }
      })
    },

    async inboxAction({ action, thread, channel, unread, until }) {
      return enqueue(async () => {
        const now = nowIso()
        const items = inboxItems()
        if (action === 'follow' || action === 'unfollow') {
          const follows = array(collection('follows')).filter(
            (follow) =>
              !(thread ? follow.thread === String(thread) : follow.channel === cleanChannel(channel)),
          )
          if (action === 'follow') {
            if (thread) follows.push({ thread: String(thread), at: now, by: 'asked' })
            else {
              const ch = cleanChannel(channel)
              if (!ch) throw new Error('关注需要频道或消息')
              follows.push({ channel: ch, at: now, by: 'asked' })
            }
          }
          await saveCollection('follows', follows)
          return { follows }
        }
        const target = thread ? rootOf(messageById(thread)) : null
        if (!target) throw new Error('收件箱操作需要消息或线程')
        if (action === 'remove') {
          delete items[target.id]
          await saveCollection('inbox', items)
          return { thread: target.id, removed: true }
        }
        if (action === 'snooze') {
          const when = parseDuration(until, currentMs())
          if (!when) throw new Error('until 需要 ISO 时间或 3h/2d 这样的时长')
          await updateInbox(target, { snoozed: when })
          return { thread: target.id, snoozed: when }
        }
        if (action === 'unsnooze') {
          await updateInbox(target, { snoozed: null })
          return { thread: target.id, snoozed: null }
        }
        if (action === 'mark' || action === 'unread') {
          await updateInbox(target, { unread: action === 'unread' ? 1 : -Number(items[target.id]?.unread || 0) })
          return { thread: target.id, unread: items[target.id]?.unread || 0 }
        }
        if (action === 'add') {
          await updateInbox(target, { unread: unread ? 1 : 0, reasons: ['added'] })
          return { thread: target.id }
        }
        throw new Error(`未知收件箱动作：${action}`)
      })
    },

    async ensureSessionRoot({ sessionId, title, channel, createdAt }) {
      return enqueue(async () => {
        const key = `${sessionId}-root`
        const existingId = t.mirror.get(key)
        if (existingId) {
          const existing = t.messages.get(String(existingId))
          if (existing) {
            if (title && existing.text !== cleanTitle(title)) {
              existing.text = cleanTitle(title) || existing.text
              existing.editedAt = nowIso()
              existing.revision = (Number(existing.revision) || 0) + 1
              await t.messages.put(existing.id, existing)
            }
            return existing
          }
        }
        const id = nextMessageId()
        const context = actorFor('dsh')
        const text = cleanTitle(title) || 'DSH 会话'
        const message = makeMessage({
          id,
          channel: channel || 'dsh',
          text,
          thread: `dsh-${sessionId}`,
          labels: { kind: 'dsh-session' },
          by: context.by,
          author: context.author,
          createdAt: createdAt || nowIso(),
          origin: 'dsh',
        })
        await t.messages.put(message.id, message)
        await t.mirror.put(key, message.id)
        await pushEvent(
          'message.posted',
          {
            from: null,
            channel: message.channel,
            text: message.text,
            re: null,
            replyTo: null,
            thread: message.thread,
            labels: message.labels,
            noSync: false,
            by: message.by,
            origin: message.origin,
          },
          context.eventActor,
          message,
          message.createdAt,
        )
        await saveState()
        return message
      })
    },

    async updateSessionTitle(sessionId, title) {
      if (!cleanTitle(title)) return null
      const rootId = t.mirror.get(`${sessionId}-root`)
      if (!rootId) return null
      return enqueue(async () => {
        const message = t.messages.get(String(rootId))
        if (!message || message.text === cleanTitle(title)) return message
        message.text = cleanTitle(title)
        message.editedAt = nowIso()
        message.revision = (Number(message.revision) || 0) + 1
        await t.messages.put(message.id, message)
        await pushEvent('message.edited', { text: message.text }, actorFor('dsh').eventActor, message)
        await saveState()
        return message
      })
    },

    async mirrorSessionMessage({ sessionId, seq, role, text, time, channel, title }) {
      const body = cleanText(text).trim()
      if (!body) return null
      return enqueue(async () => {
        const key = `${sessionId}-${seq}`
        const existingId = t.mirror.get(key)
        if (existingId) return t.messages.get(String(existingId)) || null
        const rootKey = `${sessionId}-root`
        let rootId = t.mirror.get(rootKey)
        if (!rootId) {
          // The caller normally ensures the root first; create a minimal root if not.
          const rootActor = actorFor('dsh')
          const root = makeMessage({
            id: nextMessageId(),
            channel: channel || 'dsh',
            text: cleanTitle(title) || 'DSH 会话',
            thread: `dsh-${sessionId}`,
            labels: { kind: 'dsh-session' },
            by: rootActor.by,
            author: rootActor.author,
            createdAt: time || nowIso(),
            origin: 'dsh',
          })
          await t.messages.put(root.id, root)
          await t.mirror.put(rootKey, root.id)
          await pushEvent(
            'message.posted',
            {
              from: null,
              channel: root.channel,
              text: root.text,
              re: null,
              replyTo: null,
              thread: root.thread,
              labels: root.labels,
              noSync: false,
              by: root.by,
              origin: root.origin,
            },
            rootActor.eventActor,
            root,
            root.createdAt,
          )
          rootId = root.id
        }
        const root = t.messages.get(String(rootId))
        const context = actorFor(role === 'user' ? null : 'dsh')
        const id = nextMessageId()
        const message = makeMessage({
          id,
          channel: root?.channel || channel || 'dsh',
          text: body,
          re: root?.id || null,
          thread: root?.thread || `dsh-${sessionId}`,
          labels: {},
          by: context.by,
          author: context.author,
          createdAt: time || nowIso(),
          origin: 'dsh',
        })
        await t.messages.put(message.id, message)
        await t.mirror.put(key, message.id)
        await pushEvent(
          'message.posted',
          {
            from: null,
            channel: message.channel,
            text: message.text,
            re: message.re,
            replyTo: null,
            thread: message.thread,
            labels: message.labels,
            noSync: false,
            by: message.by,
            origin: message.origin,
          },
          context.eventActor,
          message,
          message.createdAt,
        )
        await saveState()
        return message
      })
    },

    sessionInfo(sessionId) {
      if (!sessionId) return null
      const rootId = t.mirror.get(`${sessionId}-root`)
      if (!rootId) return null
      const root = t.messages.get(String(rootId))
      if (!root) return null
      return {
        sessionId,
        rootId: root.id,
        thread: root.thread,
        channel: root.channel,
        title: root.text,
      }
    },

    async saveMember({ handle, name, role, instructions, agentPreset, agentOptions, as, create = false }) {
      return enqueue(async () => {
        const normalized = cleanMemberHandle(handle)
        const context = actorFor(as)
        const members = memberList()
        const index = members.findIndex((member) => member.handle === normalized)
        if (create && index >= 0) throw new Error(`成员 ${normalized} 已存在`)
        if (!create && index < 0) throw new Error(`成员 ${normalized} 不存在，请先 create`)
        const previous = index >= 0 ? members[index] : null
        const next = {
          ...(previous || {}),
          handle: normalized,
          name: name === undefined ? (previous?.name || normalized) : (cleanTitle(name) || normalized),
          role: role === undefined ? (previous?.role || normalized) : (cleanText(role).trim().slice(0, 120) || normalized),
          instructions: instructions === undefined ? (previous?.instructions || '') : cleanText(instructions).slice(0, MAX_TEXT),
          agentPreset: agentPreset === undefined ? (previous?.agentPreset || null) : (typeof agentPreset === 'string' && agentPreset.trim() ? agentPreset.trim().slice(0, 120) : null),
          agentOptions: agentOptions === undefined ? (previous?.agentOptions || null) : cleanAgentOptions(agentOptions),
          sessionId: previous?.sessionId || null,
          source: previous?.source || 'manual',
          createdAt: previous?.createdAt || nowIso(),
          updatedAt: nowIso(),
          createdBy: previous?.createdBy || context.eventActor,
        }
        const nextList = [...members]
        if (index >= 0) nextList[index] = next
        else nextList.push(next)
        await t.members.put('all', nextList)
        await pushEvent(
          index >= 0 ? 'member.updated' : 'member.created',
          { handle: normalized, role: next.role, agentPreset: next.agentPreset },
          context.eventActor,
          null,
        )
        return { ...next, actor: memberActorId(normalized) }
      })
    },

    async removeMember({ handle, as }) {
      return enqueue(async () => {
        const normalized = cleanMemberHandle(handle)
        if (normalized === 'lead') throw new Error('lead 是 Board root，不能移除')
        const members = memberList()
        const target = members.find((member) => member.handle === normalized)
        if (!target) throw new Error(`成员 ${normalized} 不存在`)
        const actor = memberActorId(normalized)
        const open = [...t.messages.entries()].map(([, message]) => message)
          .map(effectiveTaskMessage)
          .filter((message) => message.task && message.task.for === actor && OPEN_STATES.has(message.task.state))
        if (open.length) throw new Error(`成员 ${normalized} 还有 ${open.length} 个未完成任务`)
        const context = actorFor(as)
        await t.members.put('all', members.filter((member) => member.handle !== normalized))
        await pushEvent('member.removed', { handle: normalized }, context.eventActor, null)
        return target
      })
    },

    async recordMemberDispatch({ handle, sessionId, taskId, mode, messageId, error, at }) {
      return enqueue(async () => {
        const normalized = cleanMemberHandle(handle)
        const members = memberList()
        const index = members.findIndex((member) => member.handle === normalized)
        if (index < 0) return null
        const member = {
          ...members[index],
          ...(sessionId ? { sessionId } : {}),
          lastDispatch: {
            at: at || nowIso(),
            taskId: taskId || null,
            mode: mode || null,
            messageId: messageId || null,
            error: error || null,
          },
        }
        const nextList = [...members]
        nextList[index] = member
        await t.members.put('all', nextList)
        return member
      })
    },

    async recordTaskDispatch({ id, dispatch }) {
      return enqueue(async () => {
        const message = taskMessage(id)
        const task = { ...message.task, dispatch: dispatch || null }
        writeTaskState(message, task, task.state)
        await t.messages.put(message.id, message)
        await saveState()
        return { message, task }
      })
    },

    read(query = {}) {
      const view = String(query.view || '')
      const limit = Math.max(1, Math.min(200, Number(query.limit) || 50))
      switch (view) {
        case 'status':
          return { native: true }
        case 'threads': {
          const channel = cleanChannel(query.channel)
          const text = typeof query.text === 'string' ? query.text.trim().toLowerCase() : ''
          const roots = [...t.messages.entries()]
            .map(([, message]) => message)
            .filter((message) => !message.re && !message.deleted)
            .map(effectiveTaskMessage)
            .map((root) => summary(root))
            .filter((row) => {
              if (channel && !(row.message.channel === channel || row.message.channel.startsWith(`${channel}/`))) {
                return false
              }
              if (!text) return true
              const messages = threadMessages(row.message)
              return messages.some((message) => String(message.text || '').toLowerCase().includes(text))
            })
          sortBoardRows(roots, 'threads', query.sort)
          const offset = Math.max(0, Number(query.cursor) || 0)
          const page = roots.slice(offset, offset + limit)
          return {
            cursor: String(state.seq),
            older: offset + limit < roots.length ? String(offset + limit) : null,
            threads: page,
          }
        }
        case 'thread': {
          const message = messageById(query.id)
          const root = effectiveTaskMessage(rootOf(message))
          return {
            message: root,
            replies: threadMessages(root)
              .filter((m) => m.id !== root.id)
              .sort((a, b) => compareTime(a.createdAt, b.createdAt) || Number(a.id) - Number(b.id)),
            schedules: Object.values(object(collection('schedules'))).filter((schedule) => schedule.re === root.id),
          }
        }
        case 'attachment': {
          const key = String(query.id || '')
          if (!/^[A-Za-z0-9_-]+$/.test(key)) throw new Error('无效的附件 ID')
          const file = t.attachments.get(key)
          if (!file) throw new Error('附件不存在')
          return { data: file.data, type: file.type, name: file.name }
        }
        case 'channels': {
          const rows = channelList()
          const offset = Math.max(0, Number(query.cursor) || 0)
          const page = rows.slice(offset, offset + limit)
          return { channels: page, next: offset + limit < rows.length ? String(offset + limit) : null }
        }
        case 'actors': {
          const rows = actorList().filter((actor) => actor.kind === 'agent')
          const offset = Math.max(0, Number(query.cursor) || 0)
          const page = rows.slice(offset, offset + limit)
          return { actors: page, next: offset + limit < rows.length ? String(offset + limit) : null }
        }
        case 'members': {
          const rows = memberList().map((member) => {
            const actor = memberActorId(member.handle)
            const tasks = [...t.messages.entries()].map(([, message]) => message)
              .map(effectiveTaskMessage)
              .filter((message) => message.task && message.task.for === actor && OPEN_STATES.has(message.task.state)).length
            return { ...member, actor, tasks }
          })
          const offset = Math.max(0, Number(query.cursor) || 0)
          const page = rows.slice(offset, offset + limit)
          return { members: page, next: offset + limit < rows.length ? String(offset + limit) : null }
        }
        case 'tasks': {
          const channel = cleanChannel(query.channel)
          const stateFilter = String(query.state || 'all')
          const rows = [...t.messages.entries()]
            .map(([, message]) => message)
            .filter((message) => message.task && !message.deleted)
            .map(effectiveTaskMessage)
            .filter((message) => !channel || message.channel === channel || message.channel.startsWith(`${channel}/`))
            .filter((message) => {
              const taskState = message.task.state
              if (stateFilter === 'all') return true
              if (stateFilter === 'open') return OPEN_STATES.has(taskState)
              return taskState === stateFilter
            })
            .map(summary)
          sortBoardRows(rows, 'tasks', query.sort)
          const offset = Math.max(0, Number(query.cursor) || 0)
          const page = rows.slice(offset, offset + limit)
          return { tasks: page, cursor: String(offset + page.length) }
        }
        case 'inbox': {
          const kind = String(query.kind || 'all')
          const items = Object.values(inboxItems())
            .map((item) => {
              const root = t.messages.get(String(item.thread))
              if (!root) return null
              const last = lastVisibleMessage(root)
              return { ...item, first: effectiveTaskMessage(root), last }
            })
            .filter(Boolean)
            .filter((item) => {
              const sleeping = item.snoozed !== null && item.snoozed !== undefined
              if (kind === 'snoozed') return sleeping
              if (sleeping) return false
              if (kind === 'unread') return item.unread > 0
              if (kind === 'read') return item.unread === 0
              return true
            })
          sortBoardRows(items, 'inbox', query.sort)
          return { items, cursor: String(state.seq) }
        }
        case 'follows':
          return { follows: array(collection('follows')), older: null }
        case 'schedules': {
          const channel = cleanChannel(query.channel)
          return {
            schedules: Object.values(object(collection('schedules')))
              .filter((schedule) => !channel || schedule.channel === channel)
              .sort((a, b) => Date.parse(a.next || a.first || 0) - Date.parse(b.next || b.first || 0)),
          }
        }
        case 'events': {
          const channel = cleanChannel(query.channel)
          const text = typeof query.text === 'string' ? query.text.trim().toLowerCase() : ''
          const rows = [...t.events.entries()]
            .map(([, event]) => event)
            .filter((event) => {
              if (channel && event.message?.channel !== channel) return false
              if (!text) return true
              return String(event.message?.text || event.payload?.text || '').toLowerCase().includes(text)
            })
            .sort((a, b) => Number(a.cursor) - Number(b.cursor))
          if (String(query.kind || 'latest') === 'history') {
            const after = Number(query.cursor) || 0
            const remaining = rows.filter((event) => Number(event.cursor) > after)
            const page = remaining.slice(0, 200)
            return {
              events: page,
              cursor: remaining.length > 200 ? page.at(-1)?.cursor || String(after) : String(after),
            }
          }
          const last = Math.max(1, Math.min(100, Number(query.last) || 100))
          return { events: rows.slice(-last), cursor: String(state.seq) }
        }
        case 'syncs':
          return { sources: [], syncs: [], managed: false }
        case 'schemas':
          return { schemas: array(collection('schemas')) }
        case 'watchers':
          return { watchers: array(collection('watchers')) }
        case 'grants':
          return { grants: array(collection('grants')) }
        case 'me':
          return state.me
        default:
          throw new Error('未知的 Board 视图')
      }
    },


    async fireSchedule(id, atMs = null) {
      return enqueue(async () => {
        const nowMs = atMs ?? currentMs()
        const schedules = object(collection('schedules'))
        const schedule = schedules[id]
        if (!schedule) throw new Error('定时消息不存在')
        const due = Date.parse(schedule.next || schedule.first || 0)
        if (!Number.isFinite(due) || due > nowMs) return null
        const context = actorFor(schedule.by?.profile || 'dsh')
        let target = null
        if (schedule.re) {
          try {
            target = rootOf(messageById(schedule.re))
          } catch {
            schedule.next = null
            schedule.state = 'canceled'
            schedule.canceled = { by: context.by, reason: 'dropped' }
            schedules[id] = schedule
            await saveCollection('schedules', schedules)
            return { schedule, message: null }
          }
        }
        const idMessage = nextMessageId()
        const message = makeMessage({
          id: idMessage,
          channel: target?.channel || schedule.channel,
          text: schedule.text,
          re: target?.id || null,
          thread: target?.thread || schedule.thread || uuid(),
          labels: object(schedule.labels),
          by: context.by,
          author: context.author,
          createdAt: ISO(nowMs),
          origin: 'schedule',
        })
        await t.messages.put(message.id, message)
        schedule.sent = (Number(schedule.sent) || 0) + 1
        schedule.last = ISO(nowMs)
        if (schedule.every) {
          const every = Number(schedule.every)
          if (!Number.isFinite(every) || every <= 0) {
            schedule.next = null
            schedule.state = 'canceled'
            schedule.canceled = { by: context.by, reason: 'invalid-every' }
          } else {
            const periods = Math.max(1, Math.floor(Math.max(0, nowMs - due) / every) + 1)
            const next = new Date(due + every * periods).toISOString()
            const until = schedule.until ? Date.parse(schedule.until) : Infinity
            const times = schedule.times == null ? Infinity : Number(schedule.times)
            schedule.next = next
            if (schedule.sent >= times || Date.parse(next) > until) {
              schedule.state = 'completed'
              schedule.next = null
            }
          }
        } else {
          schedule.next = null
          schedule.state = 'completed'
        }
        schedules[id] = schedule
        await notifyInbox(message)
        await saveCollection('schedules', schedules)
        await pushEvent(
          'message.posted',
          {
            from: null,
            channel: message.channel,
            text: message.text,
            re: message.re,
            replyTo: null,
            thread: message.thread,
            labels: message.labels,
            noSync: false,
            by: message.by,
            origin: message.origin,
          },
          context.eventActor,
          message,
          message.createdAt,
        )
        await saveState()
        return { schedule, message }
      })
    },

    nextSchedule() {
      const rows = Object.values(object(collection('schedules')))
        .filter((schedule) => schedule.state === 'pending' && schedule.next)
        .sort((a, b) => Date.parse(a.next) - Date.parse(b.next))
      return rows[0] || null
    },
  }
}
