// DSH-native Board host plugin.
//
// The Board is a storage-domain-backed view over the local DSH profile. Agents
// write it through DSH tools; DSH sessions are mirrored into it; the Web client
// only reads it through the authenticated connection route.

import { defineTool } from '@deepseek-ai/dsh-tools'
import z from '@deepseek-ai/schemastery'
import { boardDomain } from './domain.js'
import { BOARD_TABLES, boardTaskPrompt, createBoardStore, channelForCwd, textOfContent } from './native.js'

export const inject = ['connection', 'storageDomain', 'tools', 'sessionController', 'subagents']
export const Config = z.object({
  subagentProvider: z.string().default('spawn'),
  autoDispatch: z.boolean().default(true),
})

const MAX_BACKFILL_SESSIONS = 12
const MAX_BACKFILL_MESSAGES = 80
const MAX_SCHEDULE_DELAY = 24 * 60 * 60 * 1000
const BOARD_VIEWS = [
  'threads',
  'thread',
  'tasks',
  'inbox',
  'channels',
  'actors',
  'members',
  'follows',
  'schedules',
  'events',
  'watchers',
  'syncs',
  'schemas',
  'grants',
  'me',
  'status',
  'attachment',
]
const TASK_STATES = ['ready', 'waiting', 'claimed', 'blocked', 'completed', 'failed', 'canceled']
const TASK_ACTIONS = ['claim', 'complete', 'block', 'cancel', 'release', 'needs']
const INBOX_ACTIONS = ['list', 'add', 'remove', 'mark', 'unread', 'snooze', 'unsnooze', 'follow', 'unfollow']

const iso = (value) => new Date(value).toISOString()
const labelMap = (value) => {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return {}
  const result = {}
  for (const [key, item] of Object.entries(value)) {
    if (!key) continue
    if (typeof item === 'string' || typeof item === 'number' || typeof item === 'boolean') {
      result[key] = String(item)
    }
  }
  return result
}
const summaryTitle = (summary) => {
  const value = summary?.projections?.values?.title
  if (typeof value === 'string' && value.trim()) return value.trim()
  if (value && typeof value === 'object') {
    for (const key of ['value', 'title']) {
      if (typeof value[key] === 'string' && value[key].trim()) return value[key].trim()
    }
  }
  return null
}

export async function apply(ctx, config = {}) {
  const subagentProvider = config?.subagentProvider || 'spawn'
  const autoDispatch = config?.autoDispatch !== false
  const domain = await ctx.storageDomain.open(boardDomain)
  ctx.effect(() => () => domain.close())
  const tables = Object.fromEntries(BOARD_TABLES.map((name) => [name, domain.table(name)]))
  const store = createBoardStore({ tables })
  await store.init()

  let closed = false
  let timer
  const controller = new AbortController()
  const warn = (message, error) => console.warn('[dsh-board]', message, error?.message || error || '')

  // The route is the Web client's only data source. Every request is already
  // authenticated by the DSH connection service.
  ctx.effect(() =>
    ctx.connection.fetch.register({
      path: '/api/rs-board.read',
      methods: ['GET'],
      requestBody: 'buffered',
      async fetch(request) {
        const query = Object.fromEntries(new URL(request.url).searchParams)
        const headers = { 'cache-control': 'no-store' }
        try {
          return Response.json(store.read(query), { headers })
        } catch (error) {
          return Response.json({ error: error.message }, { status: 400, headers })
        }
      },
    }),
  )

  const sessionContext = (exec) => {
    const session = exec.agent?.session
    const sessionId = session?.id || exec.agent?.id
    const info = sessionId ? store.sessionInfo(sessionId) : null
    let agentName = 'dsh'
    try {
      if (exec.agent) agentName = ctx.subagents.namesOf(exec.agent)?.self || 'dsh'
    } catch {
      // A non-live/agentless execution keeps the legacy Board author.
    }
    return {
      session,
      sessionId,
      info,
      agentName,
      cwd: session?.header?.cwd,
      channel: info?.channel || channelForCwd(session?.header?.cwd) || 'dsh',
    }
  }

  async function dispatchReadyTasks(exec, { onlyId, force = false } = {}) {
    const report = { dispatched: [], skipped: [], errors: [] }
    const caller = exec?.agent
    if (!caller) {
      report.errors.push({ reason: 'Board dispatch requires a live DSH agent' })
      return report
    }
    let root
    try {
      root = ctx.subagents.rootOf(caller)
    } catch (error) {
      report.errors.push({ reason: `Board root unavailable: ${error.message}` })
      return report
    }
    const provider = ctx.subagents.getProvider(subagentProvider)
    if (!provider) {
      report.errors.push({ reason: `DSH subagent provider "${subagentProvider}" is not registered` })
      return report
    }
    const signal = exec.signal || new AbortController().signal
    const tasks = store.read({ view: 'tasks', state: 'ready', limit: 200 }).tasks || []
    const members = store.read({ view: 'members', limit: 200 }).members || []
    const localChildren = new Map()
    let descendants
    for (const row of tasks) {
      const task = row?.message?.task
      if (!task) continue
      if (onlyId && String(row.message.id) !== String(onlyId)) continue
      if (task.dispatch && !force) {
        report.skipped.push({ id: row.message.id, reason: 'already dispatched' })
        continue
      }
      if (!task.for) {
        report.skipped.push({ id: row.message.id, reason: 'no assignee' })
        continue
      }
      const member = members.find((item) => item.actor === task.for)
      if (!member) {
        report.errors.push({ id: row.message.id, reason: `assignee ${task.for} is not a Board member` })
        continue
      }
      if (member.handle === 'lead') {
        report.skipped.push({ id: row.message.id, reason: 'lead is the root dispatcher' })
        continue
      }
      if (member.agentPreset && !provider.capabilities.agentPreset) {
        report.errors.push({ id: row.message.id, reason: `provider "${subagentProvider}" does not support agentPreset` })
        continue
      }
      if (member.agentOptions && !provider.capabilities.agentOptions) {
        report.errors.push({ id: row.message.id, reason: `provider "${subagentProvider}" does not support agentOptions` })
        continue
      }
      const content = [{ type: 'text', text: boardTaskPrompt(row.message, member) }]
      try {
        let targetId = localChildren.get(member.handle)
        if (!targetId && descendants === undefined) {
          descendants = await ctx.subagents.listDescendants(root.id, signal)
        }
        if (!targetId && descendants !== undefined) {
          targetId = descendants.find((entry) => entry.kind === 'child' && entry.path === member.handle)?.id
        }
        let sessionId
        let messageId
        let mode
        if (targetId) {
          messageId = await ctx.subagents.sendMessage(root, targetId, content, { signal })
          sessionId = targetId
          mode = 'resumed'
        } else {
          const started = await ctx.subagents.startActivation({
            provider: subagentProvider,
            label: `Board task #${row.message.id}: ${String(row.message.text || '').slice(0, 80)}`,
            name: member.handle,
            prompt: content,
            parent: root,
            signal,
            delivery: 'parent',
            ...(exec.agent?.session?.header?.cwd ? { cwd: exec.agent.session.header.cwd } : {}),
            ...(member.agentPreset ? { agentPreset: member.agentPreset } : {}),
            ...(member.agentOptions ? { agentOptions: member.agentOptions } : {}),
          })
          sessionId = started.childId
          messageId = started.messageId
          mode = 'started'
          localChildren.set(member.handle, started.childId)
          descendants = undefined
        }
        await store.recordTaskDispatch({
          id: row.message.id,
          dispatch: { at: iso(Date.now()), member: member.handle, sessionId, mode, messageId: messageId || null },
        })
        await store.recordMemberDispatch({
          handle: member.handle,
          sessionId,
          taskId: row.message.id,
          mode,
          messageId: messageId || null,
        })
        report.dispatched.push({ id: row.message.id, member: member.handle, sessionId, mode, messageId: messageId || null })
      } catch (error) {
        await store.recordTaskDispatch({
          id: row.message.id,
          dispatch: { at: iso(Date.now()), member: member.handle, error: error.message || String(error), mode: 'error' },
        }).catch(() => {})
        report.errors.push({ id: row.message.id, member: member.handle, reason: error.message || String(error) })
      }
    }
    return report
  }

  const registerTool = (definition) => {
    ctx.effect(() => ctx.tools.register(defineTool(definition)))
  }

  registerTool({
    name: 'board_read',
    description:
      'Read the DSH Board, the local message/task/inbox board shared by the DSH user and agents. ' +
      'Start with view "threads" or "tasks", then open a thread with view "thread" and its id. ' +
      'Use "inbox" for the local user inbox, "search" through the threads view text filter, and ' +
      'the other views for channels, actors, members, follows, schedules, events, watchers, syncs, schemas, grants, me, status or an attachment. ' +
      'threads, tasks and inbox can be ordered by "time" or by task state with "status"/"status-desc"; the tasks view defaults to status.',
    parameters: {
      view: { type: 'string', required: true, enum: BOARD_VIEWS, description: 'Board view to read.' },
      id: { type: 'string', description: 'Thread root message id or attachment id.' },
      channel: { type: 'string', description: 'Channel filter.' },
      text: { type: 'string', description: 'Text filter for threads or events.' },
      state: { type: 'string', enum: ['all', 'open', ...TASK_STATES], description: 'Task state filter.' },
      kind: { type: 'string', description: 'inbox: all/unread/read/snoozed; events: latest/history.' },
      sort: { type: 'string', enum: ['time', 'status', 'status-desc'], description: 'Ordering for threads/tasks/inbox; tasks defaults to status.' },
      cursor: { type: 'string', description: 'View-specific page cursor.' },
      limit: { type: 'number', description: 'Maximum rows, bounded by the view.' },
    },
    output: {
      schema: { type: 'string' },
      render: (_args, value) => [{ type: 'text', text: value }],
    },
    async execute(args) {
      const query = { ...args }
      if (query.limit !== undefined && query.view === 'events') query.last = query.limit
      return JSON.stringify(store.read(query), null, 2)
    },
    presentCall: (args) => ({ card: 'generic', title: 'Read Board: ' + args.view, kind: 'other', rawInput: args }),
  })

  registerTool({
    name: 'board_post',
    description:
      'Post a message to the DSH Board. Without reply_to, start a new thread in a channel; with ' +
      'reply_to, reply to an existing thread. If channel is omitted, the post goes to the calling ' +
      'session\'s DSH channel. Use as to set the visible author profile (default: the caller DSH agent name).',
    parameters: {
      text: { type: 'string', required: true, description: 'Message text.' },
      channel: { type: 'string', description: 'New thread channel; ignored when reply_to is set.' },
      reply_to: { type: 'string', description: 'Message id to reply to.' },
      labels: { type: 'json', description: 'Optional label object, e.g. {"severity":"high"}.' },
      as: { type: 'string', description: 'Author profile on the Board (default: caller DSH agent name).' },
    },
    output: {
      schema: { type: 'string' },
      render: (_args, value) => [{ type: 'text', text: value }],
    },
    async execute(args, exec) {
      const context = sessionContext(exec)
      const channel = args.reply_to
        ? undefined
        : args.channel || context.info?.channel || context.channel
      const message = await store.postMessage({
        channel,
        text: args.text,
        replyTo: args.reply_to,
        labels: labelMap(args.labels),
        as: args.as || context.agentName,
      })
      return JSON.stringify(
        {
          ok: true,
          id: message.id,
          thread: message.thread,
          channel: message.channel,
          re: message.re,
          author: message.author.name,
        },
        null,
        2,
      )
    },
    presentCall: (args) => ({
      card: 'generic',
      title: args.reply_to ? 'Reply on Board' : 'Post to Board',
      kind: 'other',
      rawInput: args,
    }),
  })

  registerTool({
    name: 'board_task',
    description:
      'Create and work with tasks on the DSH Board. Create a task thread (optionally assigning it to a Board member; the Board auto-dispatches ready assigned tasks), claim it, complete it with ' +
      'a result, block it with a reason, cancel it, release a claim, or change its dependency list. ' +
      'Task ids are Board message ids.',
    parameters: {
      action: {
        type: 'string',
        required: true,
        enum: ['create', 'dispatch', ...TASK_ACTIONS],
        description: 'Task action. dispatch starts ready assigned tasks now.',
      },
      id: { type: 'string', description: 'Task message id for non-create actions.' },
      channel: { type: 'string', description: 'Channel for a new task; defaults to the session channel.' },
      text: { type: 'string', description: 'Task text when action is create.' },
      needs: { type: 'array', items: { type: 'string' }, description: 'Dependency task ids.' },
      result: { type: 'string', description: 'Result when completing a task.' },
      reason: { type: 'string', description: 'Reason for block/cancel.' },
      labels: { type: 'json', description: 'Optional task labels.' },
      assignee: { type: 'string', description: 'Optional Board agent profile the new task is for (e.g. reviewer). Only that agent can claim it.' },
      as: { type: 'string', description: 'Acting profile (default: caller DSH agent name).' },
    },
    output: {
      schema: { type: 'string' },
      render: (_args, value) => [{ type: 'text', text: value }],
    },
    async execute(args, exec) {
      const context = sessionContext(exec)
      if (args.action === 'dispatch') {
        const dispatch = await dispatchReadyTasks(exec, { onlyId: args.id, force: true })
        return JSON.stringify({ ok: true, ...dispatch }, null, 2)
      }
      if (args.action === 'create') {
        const message = await store.createTask({
          channel: args.channel || context.info?.channel || context.channel,
          text: args.text,
          as: args.as || context.agentName,
          tags: labelMap(args.labels),
          needs: args.needs || [],
          assignee: args.assignee,
        })
        const dispatch = autoDispatch ? await dispatchReadyTasks(exec, { onlyId: message.id }) : null
        return JSON.stringify(
          {
            ok: true,
            id: message.id,
            thread: message.thread,
            state: message.task.state,
            task: message.task,
            ...(dispatch ? { dispatch } : {}),
          },
          null,
          2,
        )
      }
      const result = await store.taskAction({
        action: args.action,
        id: args.id,
        as: args.as || context.agentName,
        result: args.result,
        reason: args.reason,
        needs: args.needs,
      })
      const dispatch =
        autoDispatch && ['complete', 'release', 'needs'].includes(args.action)
          ? await dispatchReadyTasks(exec)
          : null
      return JSON.stringify(
        {
          ok: true,
          id: result.message.id,
          state: result.task.state,
          previous: result.previous,
          task: result.task,
          ...(dispatch ? { dispatch } : {}),
        },
        null,
        2,
      )
    },
    presentCall: (args) => ({
      card: 'generic',
      title: args.action === 'create' ? 'Create Board task' : 'Update Board task',
      kind: 'other',
      rawInput: args,
    }),
  })

  registerTool({
    name: 'board_member',
    description:
      'Define and manage Board agent members. A member is a DSH agent identity (handle) with a role, ' +
      'instructions and optional DSH agent preset. board_task assignee must reference a member. ' +
      'Use create/update to maintain the persistent member registry; remove refuses root lead and members with open tasks.',
    parameters: {
      action: { type: 'string', required: true, enum: ['create', 'update', 'remove'], description: 'Member action.' },
      handle: { type: 'string', required: true, description: 'Unique DSH agent name/handle (lowercase letters, digits, hyphen; e.g. reviewer).' },
      name: { type: 'string', description: 'Display name.' },
      role: { type: 'string', description: 'Short role label.' },
      instructions: { type: 'string', description: 'Member-specific instructions prepended to Board task dispatch prompts.' },
      agent_preset: { type: 'string', description: 'Optional DSH agent preset id for this member (e.g. minimal).' },
      provider: { type: 'string', description: 'Optional child LLM provider override.' },
      model: { type: 'string', description: 'Optional child LLM model override.' },
      reasoning_effort: { type: 'string', description: 'Optional child reasoning effort.' },
      max_tokens: { type: 'number', description: 'Optional child max tokens.' },
      as: { type: 'string', description: 'Acting profile (default: caller DSH agent name).' },
    },
    output: {
      schema: { type: 'string' },
      render: (_args, value) => [{ type: 'text', text: value }],
    },
    async execute(args, exec) {
      const context = sessionContext(exec)
      const as = args.as || context.agentName
      if (args.action === 'remove') {
        const member = await store.removeMember({ handle: args.handle, as })
        return JSON.stringify({ ok: true, removed: member.handle }, null, 2)
      }
      const hasAgentOptions = ['provider', 'model', 'reasoning_effort', 'max_tokens'].some(
        (key) => args[key] !== undefined,
      )
      const member = await store.saveMember({
        handle: args.handle,
        name: args.name,
        role: args.role,
        instructions: args.instructions,
        agentPreset: args.agent_preset,
        agentOptions: hasAgentOptions
          ? {
              provider: args.provider,
              model: args.model,
              reasoningEffort: args.reasoning_effort,
              maxTokens: args.max_tokens,
            }
          : undefined,
        as,
        create: args.action === 'create',
      })
      return JSON.stringify({ ok: true, member }, null, 2)
    },
    presentCall: (args) => ({ card: 'generic', title: 'Board member: ' + args.action, kind: 'other', rawInput: args }),
  })

  registerTool({
    name: 'board_inbox',
    description:
      'Read and manage the DSH Board inbox. List inbox items, add or remove a thread, mark it read ' +
      'or unread, snooze/unsnooze it, or follow/unfollow a channel or thread.',
    parameters: {
      action: {
        type: 'string',
        required: true,
        enum: INBOX_ACTIONS,
        description: 'Inbox action.',
      },
      thread: { type: 'string', description: 'Thread root message id (the `thread` on an inbox item, not a discussion UUID returned by board_post/board_task).' },
      channel: { type: 'string', description: 'Channel for follow/unfollow.' },
      until: { type: 'string', description: 'Snooze time: ISO instant or 1h/2d duration.' },
      kind: {
        type: 'string',
        enum: ['all', 'unread', 'read', 'snoozed'],
        description: 'Inbox list filter.',
      },
    },
    output: {
      schema: { type: 'string' },
      render: (_args, value) => [{ type: 'text', text: value }],
    },
    async execute(args) {
      if (args.action === 'list') {
        return JSON.stringify(store.read({ view: 'inbox', kind: args.kind || 'all' }), null, 2)
      }
      const result = await store.inboxAction({
        action: args.action,
        thread: args.thread,
        channel: args.channel,
        until: args.until,
      })
      return JSON.stringify({ ok: true, ...result }, null, 2)
    },
    presentCall: (args) => ({ card: 'generic', title: 'Board inbox: ' + args.action, kind: 'other', rawInput: args }),
  })

  async function mirrorEvent(sessionId, event, { title, channel, createdAt }) {
    if (event.type === 'user/message') {
      if (event.data?.source?.kind !== 'user') return
      const text = textOfContent(event.data.content)
      if (!text) return
      await store.ensureSessionRoot({ sessionId, title: title || text, channel, createdAt })
      await store.mirrorSessionMessage({
        sessionId,
        seq: event.seq,
        role: 'user',
        text,
        time: iso(event.time),
        channel,
        title: title || text,
      })
    } else if (event.type === 'assistant/message') {
      const text = textOfContent(event.data?.message?.content)
      if (!text) return
      await store.ensureSessionRoot({ sessionId, title: title || 'DSH 会话', channel, createdAt })
      await store.mirrorSessionMessage({
        sessionId,
        seq: event.seq,
        role: 'assistant',
        text,
        time: iso(event.time),
        channel,
        title: title || 'DSH 会话',
      })
    }
  }

  const titleService = () => ctx.get('sessionTitle')
  const liveTitle = (session) => {
    try {
      return titleService()?.get?.(session)?.title || null
    } catch {
      return null
    }
  }

  async function updateTitle(session, event) {
    const title = typeof event.data?.title === 'string' ? event.data.title : ''
    if (!title) return
    if (store.sessionInfo(session.id)) {
      await store.updateSessionTitle(session.id, title)
      return
    }
    await store.ensureSessionRoot({
      sessionId: session.id,
      title,
      channel: channelForCwd(session.header?.cwd),
      createdAt: iso(session.header?.createdAt || event.time || Date.now()),
    })
  }

  ctx.on('session/event', (session, event) => {
    if (closed || session.header?.origin === 'subagent') return
    if (event.type === 'session/title') {
      updateTitle(session, event).catch((error) => warn('session title mirror failed', error))
      return
    }
    if (event.type !== 'user/message' && event.type !== 'assistant/message') return
    if (event.type === 'user/message' && event.data?.source?.kind !== 'user') return
    mirrorEvent(session.id, event, {
      title: liveTitle(session),
      channel: channelForCwd(session.header?.cwd),
      createdAt: iso(session.header?.createdAt || event.time || Date.now()),
    }).catch((error) => warn('session event mirror failed', error))
  })

  async function backfill(signal) {
    const summaries = await ctx.sessionController.list({}, signal)
    const targets = (summaries.items || [])
      .filter((summary) => !summary.blank && summary.origin !== 'subagent')
      .slice(0, MAX_BACKFILL_SESSIONS)
    for (const summary of targets) {
      if (signal.aborted || closed) return
      const sessionId = summary.sessionId
      const channel = channelForCwd(summary.cwd)
      const createdAt = iso(summary.updatedAt || Date.now())
      const title = summaryTitle(summary)
      let page
      try {
        page = await ctx.sessionController.events(
          { address: { kind: 'session', sessionId }, maxMessages: MAX_BACKFILL_MESSAGES },
          signal,
        )
      } catch (error) {
        warn(`session history read failed for ${sessionId}`, error)
        continue
      }
      const events = (page.records || [])
        .filter((record) => record?.type === 'event' && record.event)
        .map((record) => record.event)
        .sort((a, b) => a.seq - b.seq)
      const firstUser = events
        .map((event) =>
          event.type === 'user/message' && event.data?.source?.kind === 'user'
            ? textOfContent(event.data.content)
            : '',
        )
        .find(Boolean)
      const rootTitle = title || firstUser || 'DSH 会话'
      await store.ensureSessionRoot({ sessionId, title: rootTitle, channel, createdAt })
      for (const event of events) {
        if (signal.aborted || closed) return
        await mirrorEvent(sessionId, event, { title: rootTitle, channel, createdAt })
      }
    }
  }

  function armSchedule() {
    if (closed) return
    clearTimeout(timer)
    timer = undefined
    const schedule = store.nextSchedule()
    if (!schedule?.next) return
    const due = Date.parse(schedule.next)
    const delay = Math.max(
      0,
      Math.min(Number.isFinite(due) ? due - Date.now() : 60_000, MAX_SCHEDULE_DELAY),
    )
    timer = setTimeout(async () => {
      timer = undefined
      if (closed) return
      try {
        await store.fireSchedule(schedule.id)
      } catch (error) {
        warn(`schedule ${schedule.id} failed`, error)
        if (!closed) timer = setTimeout(armSchedule, 60_000)
        return
      }
      armSchedule()
    }, delay)
  }

  // The backfill runs after the read route and tools are available, so the
  // Board is usable immediately while sessions stream in. The signal stops it
  // before the domain handle closes.
  ctx.effect(() => {
    backfill(controller.signal).catch((error) => warn('session backfill failed', error))
    armSchedule()
    return () => {
      closed = true
      controller.abort()
      clearTimeout(timer)
    }
  })
}
