import test from 'node:test'
import assert from 'node:assert/strict'
import { BOARD_TABLES, boardTaskPrompt, createBoardStore } from '../native.js'

class Table {
  constructor() {
    this.records = new Map()
  }
  get(key) {
    return this.records.get(key)
  }
  entries() {
    return this.records.entries()
  }
  async put(key, value) {
    this.records.set(key, value)
  }
}

function makeStore(clock) {
  const tables = Object.fromEntries(BOARD_TABLES.map((name) => [name, new Table()]))
  let tick = 0
  const store = createBoardStore({
    tables,
    me: {
      actor: 'local:user:tester',
      principal: 'local:user:tester',
      kind: 'person',
      handle: 'tester',
      name: 'tester',
      avatar: null,
      profile: null,
      can: {},
    },
    now: clock || (() => new Date(Date.UTC(2026, 11, 18, 6, 0, tick++))),
    uuid: () => `thread-${tick}`,
  })
  return { store, tables }
}

test('posts, replies and board views stay consistent', async () => {
  const { store } = makeStore()
  await store.init()
  const root = await store.postMessage({ channel: 'general', text: 'hello board', as: 'qa' })
  const reply = await store.postMessage({ replyTo: root.id, text: 'reply here', as: 'fixer' })
  assert.equal(root.re, null)
  assert.equal(reply.re, root.id)
  assert.equal(reply.thread, root.thread)
  assert.equal(store.read({ view: 'threads' }).threads.length, 1)
  assert.equal(store.read({ view: 'thread', id: root.id }).replies.length, 1)
  assert.equal(store.read({ view: 'channels' }).channels[0].path, 'general')
  assert.equal(store.read({ view: 'channels' }).channels[0].messages, 2)
  assert.equal(store.read({ view: 'actors' }).actors.length, 2)
  assert.ok(store.read({ view: 'actors' }).actors.every((actor) => actor.kind === 'agent'))
  assert.equal(store.read({ view: 'events' }).events.length, 2)
  assert.equal(store.read({ view: 'me' }).name, 'tester')
  assert.equal(store.read({ view: 'status' }).native, true)
  assert.deepEqual(store.read({ view: 'syncs' }), { sources: [], syncs: [], managed: false })
})

test('following a channel feeds the inbox and supports read/snooze actions', async () => {
  const { store } = makeStore()
  await store.init()
  await store.inboxAction({ action: 'follow', channel: 'general' })
  await store.postMessage({ channel: 'general', text: 'agent update', as: 'qa' })
  let inbox = store.read({ view: 'inbox' })
  assert.equal(inbox.items.length, 1)
  assert.equal(inbox.items[0].unread, 1)
  assert.equal(inbox.items[0].first.text, 'agent update')
  assert.deepEqual(inbox.items[0].reasons, ['channel'])

  const thread = inbox.items[0].thread
  await store.inboxAction({ action: 'mark', thread })
  assert.equal(store.read({ view: 'inbox', kind: 'unread' }).items.length, 0)
  assert.equal(store.read({ view: 'inbox', kind: 'read' }).items.length, 1)

  await store.inboxAction({ action: 'snooze', thread, until: '2h' })
  assert.equal(store.read({ view: 'inbox' }).items.length, 0)
  assert.equal(store.read({ view: 'inbox', kind: 'snoozed' }).items.length, 1)
  await store.inboxAction({ action: 'unsnooze', thread })
  assert.equal(store.read({ view: 'inbox' }).items.length, 1)

  await store.inboxAction({ action: 'remove', thread })
  assert.equal(store.read({ view: 'inbox' }).items.length, 0)
})

test('tasks enforce claims, results and dependency readiness', async () => {
  const { store } = makeStore()
  await store.init()
  const first = await store.createTask({ channel: 'work', text: 'first task', as: 'qa' })
  const second = await store.createTask({
    channel: 'work',
    text: 'second task',
    needs: [first.id],
    as: 'qa',
  })
  assert.equal(first.task.state, 'ready')
  assert.equal(second.task.state, 'waiting')
  await assert.rejects(store.taskAction({ action: 'claim', id: second.id, as: 'qa' }), /不能认领/)
  const claimed = await store.taskAction({ action: 'claim', id: first.id, as: 'qa' })
  assert.equal(claimed.task.state, 'claimed')
  assert.equal(claimed.task.claim.actor, 'local:user:tester+qa')
  const done = await store.taskAction({ action: 'complete', id: first.id, as: 'qa', result: 'done' })
  assert.equal(done.task.state, 'completed')
  const open = store.read({ view: 'tasks', state: 'open' })
  assert.equal(open.tasks.length, 1)
  assert.equal(open.tasks[0].message.id, second.id)
  assert.equal(open.tasks[0].message.task.state, 'ready')
  assert.equal(store.read({ view: 'tasks', state: 'completed' }).tasks.length, 1)
  assert.ok(store.read({ view: 'events' }).events.some((event) => event.type === 'task.ready'))
})

test('expired claims show as ready and can be reclaimed', async () => {
  let at = Date.UTC(2026, 11, 18, 7, 0, 0)
  const { store } = makeStore(() => new Date(at))
  await store.init()
  const task = await store.createTask({ channel: 'work', text: 'lease task', as: 'qa' })
  await store.taskAction({ action: 'claim', id: task.id, as: 'qa' })
  at += 16 * 60_000

  const stale = store.read({ view: 'tasks' }).tasks[0].message
  assert.equal(stale.task.state, 'ready')
  assert.equal(stale.task.claim, null)

  await assert.rejects(
    store.taskAction({ action: 'complete', id: task.id, as: 'qa', result: 'late' }),
    /只有认领者/,
  )
  const reclaimed = await store.taskAction({ action: 'claim', id: task.id, as: 'fixer' })
  assert.equal(reclaimed.task.state, 'claimed')
  assert.equal(reclaimed.task.claim.actor, 'local:user:tester+fixer')
  assert.ok(store.read({ view: 'events' }).events.some((event) => event.type === 'task.expired'))
})

test('assigned tasks include the assignee and only the assignee can claim', async () => {
  const { store } = makeStore()
  await store.init()
  await store.saveMember({ handle: 'reviewer', as: 'lead', create: true })
  const assigned = await store.createTask({
    channel: 'work',
    text: 'assigned task',
    as: 'qa',
    assignee: 'reviewer',
  })
  assert.equal(assigned.task.for, 'local:user:tester+reviewer')
  const actors = store.read({ view: 'actors' }).actors
  assert.ok(actors.some((actor) => actor.handle === 'tester/reviewer'))
  assert.ok(actors.every((actor) => actor.kind === 'agent'))
  await assert.rejects(
    store.taskAction({ action: 'claim', id: assigned.id, as: 'qa' }),
    /任务已指派给 reviewer/,
  )
  const claimed = await store.taskAction({ action: 'claim', id: assigned.id, as: 'reviewer' })
  assert.equal(claimed.task.state, 'claimed')
  assert.equal(claimed.task.claim.actor, 'local:user:tester+reviewer')
})


test('members seed from existing agents and validate task assignees', async () => {
  const { store, tables } = makeStore()
  await tables.messages.put('1', {
    id: '1',
    channel: 'work',
    text: 'hello',
    thread: 't1',
    createdAt: '2026-12-18T06:00:00.000Z',
    labels: {},
    by: { actor: 'local:user:tester+reviewer', principal: 'local:user:tester', profile: 'reviewer' },
    author: { kind: 'agent', handle: 'tester/reviewer', name: 'reviewer' },
  })
  await store.init()
  const seeded = store.read({ view: 'members' }).members
  assert.ok(seeded.some((member) => member.handle === 'reviewer'))
  assert.equal(seeded.find((member) => member.handle === 'reviewer').source, 'seed')

  await assert.rejects(
    store.createTask({ channel: 'work', text: 'bad assignee', as: 'lead', assignee: 'ghost' }),
    /成员 ghost 不存在/,
  )
  const member = await store.saveMember({
    handle: 'researcher',
    name: 'Researcher',
    role: 'research',
    instructions: 'Search and summarize.',
    agentPreset: 'minimal',
    as: 'lead',
    create: true,
  })
  assert.equal(member.agentPreset, 'minimal')
  assert.match(member.actor, /\+researcher$/)
  const task = await store.createTask({
    channel: 'work',
    text: 'research task',
    as: 'lead',
    assignee: 'researcher',
  })
  assert.equal(task.task.for, 'local:user:tester+researcher')
  const listed = store.read({ view: 'members' }).members.find((item) => item.handle === 'researcher')
  assert.equal(listed.tasks, 1)
  assert.equal(listed.agentPreset, 'minimal')
  await assert.rejects(store.removeMember({ handle: 'lead', as: 'lead' }), /不能移除/)
  await assert.rejects(store.removeMember({ handle: 'researcher', as: 'lead' }), /未完成任务/)
})


test('member dispatch prompt carries the task id and text', () => {
  const prompt = boardTaskPrompt(
    { id: '42', text: 'verify the board', task: { state: 'ready' } },
    { handle: 'reviewer', name: 'Reviewer', role: 'reviewer', instructions: 'Stay concise.' },
  )
  assert.match(prompt, /Board 任务 #42/)
  assert.match(prompt, /verify the board/)
  assert.match(prompt, /board_task\(\{ action: "claim", id: "42" \}\)/)
  assert.match(prompt, /Stay concise\./)
  assert.doesNotMatch(prompt, /undefined/)
})


test('dispatch markers persist, release re-arms, and expired claims clear them', async () => {
  let tick = Date.UTC(2026, 11, 21, 6, 0, 0)
  const { store } = makeStore(() => new Date(tick))
  await store.init()
  await store.saveMember({ handle: 'reviewer', as: 'lead', create: true })
  const task = await store.createTask({ channel: 'work', text: 'dispatchable', as: 'lead', assignee: 'reviewer' })
  const marked = await store.recordTaskDispatch({
    id: task.id,
    dispatch: { member: 'reviewer', sessionId: 's-child', mode: 'started' },
  })
  assert.equal(marked.task.dispatch.sessionId, 's-child')
  let read = store.read({ view: 'tasks', state: 'ready' }).tasks.find((row) => row.message.id === task.id)
  assert.equal(read.message.task.dispatch.mode, 'started')
  await store.taskAction({ action: 'claim', id: task.id, as: 'reviewer' })
  const released = await store.taskAction({ action: 'release', id: task.id, as: 'reviewer' })
  assert.equal(released.task.dispatch, null)
  await store.recordTaskDispatch({ id: task.id, dispatch: { member: 'reviewer', mode: 'started' } })
  await store.taskAction({ action: 'claim', id: task.id, as: 'reviewer' })
  tick += 16 * 60_000
  read = store.read({ view: 'tasks', state: 'ready' }).tasks.find((row) => row.message.id === task.id)
  assert.equal(read.message.task.state, 'ready')
  assert.equal(read.message.task.dispatch, null)
})

test('completing a dependency makes the dependent task ready', async () => {
  const { store } = makeStore()
  await store.init()
  await store.saveMember({ handle: 'reviewer', as: 'lead', create: true })
  const parent = await store.createTask({ channel: 'work', text: 'parent', as: 'lead' })
  const child = await store.createTask({
    channel: 'work',
    text: 'child',
    as: 'lead',
    assignee: 'reviewer',
    needs: [parent.id],
  })
  assert.equal(child.task.state, 'waiting')
  await store.taskAction({ action: 'claim', id: parent.id, as: 'lead' })
  await store.taskAction({ action: 'complete', id: parent.id, as: 'lead', result: 'done' })
  const rows = store.read({ view: 'tasks', state: 'ready' }).tasks
  assert.ok(rows.some((row) => row.message.id === child.id))
})

test('session mirroring is deduplicated and follows title edits', async () => {
  const { store } = makeStore()
  await store.init()
  const root = await store.ensureSessionRoot({
    sessionId: 'session-a',
    title: 'Session title',
    channel: 'dsh/demo',
  })
  await store.mirrorSessionMessage({
    sessionId: 'session-a',
    seq: 1,
    role: 'user',
    text: 'hello dsh',
    time: new Date(Date.UTC(2026, 11, 18, 6, 0, 0)).toISOString(),
  })
  await store.mirrorSessionMessage({
    sessionId: 'session-a',
    seq: 1,
    role: 'user',
    text: 'duplicate',
  })
  await store.mirrorSessionMessage({
    sessionId: 'session-a',
    seq: 2,
    role: 'assistant',
    text: 'hello back',
  })
  const info = store.sessionInfo('session-a')
  assert.equal(info.rootId, root.id)
  const thread = store.read({ view: 'thread', id: info.rootId })
  assert.equal(thread.replies.length, 2)
  assert.equal(thread.replies[0].author.kind, 'person')
  assert.equal(thread.replies[1].author.name, 'DSH')
  await store.updateSessionTitle('session-a', 'Renamed session')
  assert.equal(store.sessionInfo('session-a').title, 'Renamed session')
  assert.equal(store.read({ view: 'threads' }).threads[0].message.labels.kind, 'dsh-session')
})

test('legacy schedules fire once through the native scheduler', async () => {
  const { store, tables } = makeStore()
  await store.init()
  const schedules = tables.schedules.get('all')
  schedules.s1 = {
    id: 's1',
    channel: 'general',
    text: 'scheduled reminder',
    first: '2026-12-18T07:00:00.000Z',
    next: '2026-12-18T07:00:00.000Z',
    state: 'pending',
    sent: 0,
    by: { profile: 'dsh' },
    createdAt: '2026-12-18T06:00:00.000Z',
  }
  await tables.schedules.put('all', schedules)
  assert.equal(store.nextSchedule().id, 's1')
  assert.equal(await store.fireSchedule('s1', Date.parse('2026-12-18T06:59:00.000Z')), null)
  const fired = await store.fireSchedule('s1', Date.parse('2026-12-18T07:00:00.000Z'))
  assert.equal(fired.message.text, 'scheduled reminder')
  assert.equal(fired.schedule.state, 'completed')
  assert.equal(store.nextSchedule(), null)
  assert.ok(store.read({ view: 'events' }).events.some((event) => event.text === undefined && event.message?.text === 'scheduled reminder'))
})

test('repeated schedules align to the next future occurrence', async () => {
  const { store, tables } = makeStore()
  await store.init()
  const schedules = tables.schedules.get('all')
  schedules.s2 = {
    id: 's2',
    channel: 'general',
    text: 'repeat reminder',
    first: '2026-12-18T07:00:00.000Z',
    next: '2026-12-18T07:00:00.000Z',
    every: 60_000,
    state: 'pending',
    sent: 0,
    by: { profile: 'dsh' },
  }
  await tables.schedules.put('all', schedules)
  const fired = await store.fireSchedule('s2', Date.parse('2026-12-18T07:05:00.000Z'))
  assert.equal(fired.message.text, 'repeat reminder')
  assert.equal(fired.schedule.state, 'pending')
  assert.equal(fired.schedule.next, '2026-12-18T07:06:00.000Z')
  assert.equal(fired.schedule.sent, 1)
})

test('schedules with a missing target are canceled instead of retried immediately', async () => {
  const { store, tables } = makeStore()
  await store.init()
  const schedules = tables.schedules.get('all')
  schedules.s9 = {
    id: 's9',
    channel: 'general',
    text: 'missing target',
    re: '999',
    first: '2026-12-18T07:00:00.000Z',
    next: '2026-12-18T07:00:00.000Z',
    state: 'pending',
    sent: 0,
    by: { profile: 'dsh' },
  }
  await tables.schedules.put('all', schedules)
  const fired = await store.fireSchedule('s9', Date.parse('2026-12-18T07:00:00.000Z'))
  assert.equal(fired.message, null)
  assert.equal(fired.schedule.state, 'canceled')
  assert.equal(fired.schedule.next, null)
  assert.equal(fired.schedule.canceled.reason, 'dropped')
  assert.equal(store.nextSchedule(), null)
})

test('status sorting groups task states and keeps ordinary threads last', async () => {
  const { store } = makeStore()
  await store.init()
  const ready = await store.createTask({ channel: 'work', text: 'ready', as: 'qa' })
  const waiting = await store.createTask({
    channel: 'work',
    text: 'waiting',
    needs: [ready.id],
    as: 'qa',
  })
  const claimed = await store.createTask({ channel: 'work', text: 'claimed', as: 'qa' })
  await store.taskAction({ action: 'claim', id: claimed.id, as: 'qa' })
  const blocked = await store.createTask({ channel: 'work', text: 'blocked', as: 'qa' })
  await store.taskAction({ action: 'block', id: blocked.id, reason: 'wait', as: 'qa' })
  const completed = await store.createTask({ channel: 'work', text: 'completed', as: 'qa' })
  await store.taskAction({ action: 'claim', id: completed.id, as: 'qa' })
  await store.taskAction({ action: 'complete', id: completed.id, as: 'qa' })
  const canceled = await store.createTask({ channel: 'work', text: 'canceled', as: 'qa' })
  await store.taskAction({ action: 'cancel', id: canceled.id, as: 'qa' })

  assert.deepEqual(
    store.read({ view: 'tasks' }).tasks.map((row) => row.message.task.state),
    ['ready', 'waiting', 'claimed', 'blocked', 'completed', 'canceled'],
  )
  assert.deepEqual(
    store.read({ view: 'tasks', sort: 'status-desc' }).tasks.map((row) => row.message.task.state),
    ['canceled', 'completed', 'blocked', 'claimed', 'waiting', 'ready'],
  )
  assert.equal(Number(store.read({ view: 'tasks', sort: 'time' }).tasks[0].message.id), Number(canceled.id))

  await store.inboxAction({ action: 'follow', channel: 'work' })
  const normal = await store.postMessage({ channel: 'work', text: 'ordinary thread', as: 'qa' })
  await store.ensureSessionRoot({ sessionId: 'sort-session', title: 'Sort session', channel: 'work' })
  const threadStates = store
    .read({ view: 'threads', sort: 'status' })
    .threads.map((row) => {
      if (row.message.task) return row.message.task.state
      return row.message.labels?.kind === 'dsh-session' ? 'session' : 'message'
    })
  assert.equal(threadStates.at(-1), 'message')
  assert.ok(threadStates.indexOf('session') < threadStates.indexOf('message'))
  assert.equal(threadStates.filter((state) => state === 'message').length, 1)
  const inbox = store.read({ view: 'inbox', sort: 'status' }).items
  assert.equal(inbox.at(-1).first.id, normal.id)
})
