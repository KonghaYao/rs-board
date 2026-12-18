// DSH supplies React and the tab registry. The plugin injects and removes its own styles. No build step.
window.__ModuleLoader__.load({
  id: 'dsh-rs-board',
  factory(require) {
    const { createElement: h, Fragment, useState, useRef, useEffect } = require('react')
    const styles = `
.rsb {
  --ink: var(--dsw-alias-label-primary, CanvasText);
  --muted: var(--dsw-alias-label-tertiary, var(--dsw-alias-label-secondary, GrayText));
  --line: var(--dsw-alias-border-l2, color-mix(in srgb, var(--ink) 10%, transparent));
  --wash: color-mix(in srgb, var(--ink) 4%, transparent);
  --blue: var(--dsw-alias-state-business-primary, var(--dsw-alias-link, light-dark(#4176e6,#91b4ff)));
  display:flex; flex-direction:column; width:100%; height:100%; min-height:0;
  overflow:hidden; font-size:13px; line-height:1.55;
  color:var(--ink); container-type:inline-size;
}
.rsb *, .rsb *::before {box-sizing:border-box}
.rsb button,.rsb select,.rsb input,.rsb-launch {
  color:inherit;font:inherit;border:0;border-radius:var(--dsw-radius-sm, 8px);background:transparent;min-width:0;
}
.rsb button,.rsb select,.rsb summary,.rsb-launch {cursor:pointer}
.rsb button,.rsb-launch {padding:5px 8px; display:flex; gap:6px; align-items:center;justify-content:center}
.rsb-launch {font-size:13px;color:var(--dsw-alias-label-secondary,GrayText);--wash:color-mix(in srgb,CanvasText 4%,transparent)}
.rsb button:disabled {cursor:default;opacity:.5}
.rsb button:hover:not(:disabled),.rsb select:hover,.rsb-launch:hover,.rsb summary:hover {background:var(--dsw-alias-interactive-bg-hover,var(--wash))}
.rsb :focus-visible,.rsb-launch:focus-visible {outline:2px solid var(--blue,var(--dsw-alias-state-business-primary,#4d76ef));outline-offset:-2px}
.rsb svg,.rsb-launch svg {flex:none}
.rsb .line,.rsb .bar,.rsb .tools,.rsb .meta,.rsb footer,.rsb .tags {display:flex;align-items:center;gap:8px;min-width:0}
.rsb .grow {flex:1;min-width:0}
.rsb .cut {white-space:nowrap;overflow:hidden;text-overflow:ellipsis;min-width:0}
.rsb .bar {padding:2px 14px 0;gap:5px;border-bottom:.5px solid var(--line);min-height:41px;flex-shrink:0}
.rsb .bar button,.rsb .bar select {white-space:nowrap;color:var(--muted);flex-shrink:0}
.rsb .bar .active {color:var(--blue);font-weight:500;position:relative}
.rsb .bar .active:after {content:"";position:absolute;height:2px;background:currentColor;bottom:-5px;left:6px;right:6px;border-radius:2px}
.rsb .bar select {width:63px;padding:4px 2px}
.rsb .bar select.active {width:90px}
.rsb .tools {padding:12px 18px;border-bottom:.5px solid var(--line);flex-shrink:0}
.rsb .tools select,.rsb .search {background:var(--wash);border-radius:8px;min-width:0;height:32px;padding:0 8px}
.rsb .tools select {max-width:52%;text-overflow:ellipsis}
.rsb .search {color:var(--muted);flex:1;display:flex;gap:6px;align-items:center}
.rsb input {width:100%;padding:0;color:var(--ink);outline:none}
.rsb .search:focus-within {box-shadow:inset 0 0 0 1px var(--blue)}
.rsb .scroll {min-height:0;overflow:auto;overscroll-behavior:contain;flex:1;scrollbar-width:thin}
.rsb .table {display:block;min-width:0}
.rsb .thead,.rsb .trow {display:grid;grid-template-columns:var(--cols);align-items:start;column-gap:0}
.rsb .thead {position:sticky;top:0;z-index:2;background:var(--dsw-alias-bg-base,Canvas);border-bottom:.5px solid var(--line);color:var(--muted);font-size:11px;font-weight:500;line-height:18px}
.rsb .th,.rsb .td {min-width:0;padding:7px 8px;text-align:start;vertical-align:top}
.rsb .th:first-child,.rsb .td:first-child {padding-left:14px}
.rsb .th:last-child,.rsb .td:last-child {padding-right:14px}
.rsb .td {line-height:1.45}
.rsb .trow {width:100%;border-bottom:.5px solid var(--line);border-radius:0;background:transparent;color:inherit;font:inherit;text-align:start;cursor:default;padding:0;gap:0;justify-content:stretch}
.rsb button.trow,.rsb .trow.clickable {cursor:pointer}
.rsb .trow:hover {background:var(--dsw-alias-interactive-bg-hover)}
.rsb .title-line {display:flex;align-items:center;gap:6px;min-width:0}
.rsb .title {color:var(--ink);font-size:13px;line-height:20px}
.rsb .sub {display:flex;flex-wrap:wrap;align-items:center;gap:3px 6px;margin-top:2px;font-size:11px;line-height:18px;color:var(--muted);min-width:0}
.rsb .sub .pill {padding:1px 5px;font-size:11px}
.rsb .reply {display:inline-flex;min-width:0;max-width:100%;color:var(--muted);font-size:11px;line-height:18px;border:0;padding:0;margin:0;overflow:hidden;white-space:nowrap;text-overflow:ellipsis}
.rsb .author-cell {display:flex;align-items:center;gap:6px;min-width:0}
.rsb .author-cell .face {width:20px;height:20px;font-size:10px}
.rsb .col-time {white-space:nowrap;font-variant-numeric:tabular-nums}
.rsb .td.col-time {display:flex;flex-direction:column;align-items:flex-end;gap:1px}
.rsb .th.col-time {text-align:right}
.rsb .th.col-threads,.rsb .td.col-threads,.rsb .th.col-messages,.rsb .td.col-messages {text-align:right}
.rsb .col-channel,.rsb .col-author {white-space:nowrap}
.rsb .col-more {text-align:center;padding-inline:4px}
.rsb .col-status {white-space:nowrap}
.rsb .col-owner,.rsb .col-channel,.rsb .col-author {white-space:nowrap}
.rsb .owner-cell {display:flex;flex-direction:column;gap:2px;min-width:0}
.rsb .owner-cell .channel {max-width:100%}
.rsb .sorthead {display:inline-flex;align-items:center;justify-content:flex-start;gap:2px;min-height:18px;padding:0;background:transparent;color:inherit;font-size:inherit;font-weight:inherit;line-height:inherit;white-space:nowrap}
.rsb .sorthead.active {color:var(--ink)}
.rsb .sorthead:hover:not(:disabled) {background:var(--wash)}
.rsb .thead .col-more {text-align:center}
.rsb .link {color:var(--blue);font-size:11px;line-height:18px;min-height:18px;padding:0 2px;gap:4px;white-space:nowrap}
.rsb .link:hover {background:var(--wash)}
.rsb .tdetail {padding:10px 14px 12px;border-bottom:.5px solid var(--line);background:var(--wash);min-width:0}
.rsb .tdetail pre {margin:0}
.rsb .title.cut {display:block;flex:1}
.rsb .row-actions {display:flex;align-items:center;gap:4px;min-width:0;flex-wrap:wrap}
.rsb .row-actions .cut {flex:1;min-width:0}
.rsb .thread-author .channel {max-width:100%}
.rsb .table-threads {--cols:92px minmax(0,1fr) 160px 64px}
.rsb .table-tasks {--cols:92px minmax(0,1fr) 160px 64px}
.rsb .table-inbox {--cols:92px minmax(0,1fr) 160px 64px}
.rsb .table-channels {--cols:minmax(0,1fr) 72px 72px}
.rsb .table-actors {--cols:minmax(0,1fr) minmax(0,1fr) 64px 44px}
.rsb .table-follows {--cols:60px minmax(0,1fr) 64px 44px}
.rsb .table-schedules {--cols:100px minmax(0,1fr) 112px 44px}
.rsb .table-events {--cols:108px 96px minmax(0,1fr) 64px 44px}
.rsb .table-watchers {--cols:minmax(0,1fr) minmax(0,1fr) 64px 44px}
.rsb .table-schemas {--cols:minmax(0,1fr) 48px 58px minmax(0,1fr) 44px}
.rsb .table-grants {--cols:48px minmax(0,1fr) minmax(0,1fr) 44px}
.rsb .table-me {--cols:minmax(0,1fr) minmax(0,1fr) 60px minmax(0,1fr) 44px}
.rsb .table-syncs {--cols:minmax(0,1fr) 44px}
.rsb .thread-table {--cols:150px minmax(0,1fr)}
.rsb .thread-row {display:grid;grid-template-columns:var(--cols);border-bottom:.5px solid var(--line)}
.rsb .thread-meta {display:flex;align-items:flex-start;gap:8px;min-width:0;padding:10px 8px 10px 14px;border-right:.5px solid var(--line)}
.rsb .thread-author {display:flex;flex-direction:column;gap:2px;min-width:0}
.rsb .thread-author .dim {font-size:11px;line-height:16px}
.rsb .thread-content {min-width:0;padding:10px 14px 12px 12px}
.rsb .thread-content .body {margin:0}
.rsb .thread-content .tags {margin-top:6px}
.rsb .thread-content details {margin-top:6px}
.rsb .thread-content .file {margin-top:6px}
.rsb .meta,.rsb footer,.rsb .dim,.rsb .tags {font-size:12px;color:var(--muted)}
.rsb .meta {line-height:1.5;gap:7px}
.rsb .who {color:var(--ink);font-weight:550}
.rsb .face {flex:none;display:grid;place-items:center;border-radius:50%;width:23px;height:23px;font-size:11px;font-weight:650;background:color-mix(in srgb,currentColor 12%,transparent)}
.rsb .channel {color:var(--blue);max-width:43%}
.rsb .body {display:block;white-space:pre-wrap;word-break:break-word;font-size:var(--dsh-content-font-size,14px);line-height:1.65;margin:7px 0 0;user-select:text}
.rsb .preview {display:-webkit-box;-webkit-line-clamp:4;-webkit-box-orient:vertical;overflow:hidden}
.rsb .tags {flex-wrap:wrap;gap:5px;margin-top:9px}
.rsb .pill {background:var(--wash);border-radius:5px;display:inline-flex;align-items:center;gap:4px;padding:2px 6px;font-size:12px;max-width:100%;overflow-wrap:anywhere}
.rsb .pill.tone {white-space:nowrap;overflow-wrap:normal}
.rsb .pill.muted {color:var(--muted)}
.rsb .tone {background:color-mix(in srgb,currentColor 10%,transparent);font-weight:500}
.rsb .tags:empty {display:none}
.rsb .dot {display:inline-block;width:7px;height:7px;border-radius:50%;background:currentColor;flex:none}
.rsb .empty {display:flex;min-height:145px;flex-direction:column;justify-content:center;gap:10px;align-items:center;text-align:center;padding:24px;color:var(--muted);overflow-wrap:anywhere}
.rsb .warn {padding:10px 16px;color:var(--dsw-alias-state-error-primary,light-dark(#aa450d,#ffc390));background:var(--wash);overflow-wrap:anywhere}
.rsb .paging {display:flex;justify-content:center;padding:14px;gap:10px;align-items:center;color:var(--muted)}
.rsb .file {font-size:12px;margin:7px 0;background:var(--wash);color:var(--blue);max-width:100%}
.rsb details summary {list-style-position:inside;color:var(--muted);font-size:12px;margin-top:9px}
.rsb pre {line-height:1.6;margin:7px 0;padding:10px 12px;white-space:pre-wrap;overflow-wrap:anywhere;font-size:12px;font-family:var(--ds-font-family-code,ui-monospace,monospace);background:var(--wash);border-radius:8px;user-select:text}
.rsb footer {padding:8px 16px;gap:7px;flex-shrink:0;border-top:.5px solid var(--line);font-size:11px}
.rsb footer button {padding:1px 3px;font-size:11px}
@container (max-width:365px) {
 .rsb .bar {gap:0;padding-inline:6px}
 .rsb .bar button {padding-inline:5px}
 .rsb .tools {padding:12px}
 .rsb .bar select {width:54px}
 .rsb .bar select.active {width:76px}
 .rsb .bar .active:after {bottom:-4px}
 .rsb .table-threads,.rsb .table-inbox,.rsb .table-tasks {--cols:92px minmax(0,1fr) 58px}
 .rsb .table-threads .col-owner,.rsb .table-inbox .col-owner,.rsb .table-tasks .col-owner {display:none}
 .rsb .table-actors {--cols:minmax(0,1fr) 60px 44px}
 .rsb .table-actors .col-handle {display:none}
 .rsb .table-follows {--cols:52px minmax(0,1fr) 44px}
 .rsb .table-follows .col-time {display:none}
 .rsb .table-schedules {--cols:minmax(0,1fr) 56px 44px}
 .rsb .table-schedules .col-channel {display:none}
 .rsb .table-events {--cols:90px minmax(0,1fr) 56px 44px}
 .rsb .table-events .col-channel {display:none}
 .rsb .table-watchers {--cols:minmax(0,1fr) minmax(0,1fr) 44px}
 .rsb .table-watchers .col-hash {display:none}
 .rsb .table-schemas {--cols:minmax(0,1fr) 44px 44px}
 .rsb .table-schemas .col-source,.rsb .table-schemas .col-desc {display:none}
 .rsb .table-grants {--cols:48px minmax(0,1fr) 44px}
 .rsb .table-grants .col-can {display:none}
 .rsb .table-me {--cols:minmax(0,1fr) 60px 44px}
 .rsb .table-me .col-handle,.rsb .table-me .col-actor {display:none}
 .rsb .thread-table {--cols:104px minmax(0,1fr)}
 .rsb .thread-meta {gap:6px;padding:8px}
 .rsb .thread-content {padding:8px 10px}
}`
    const views = {
      threads: '动态',
      tasks: '任务',
      inbox: '收件箱',
      channels: '频道',
      actors: '成员',
      follows: '关注',
      schedules: '定时消息',
      events: '事件',
      watchers: '监听器',
      syncs: '同步源',
      schemas: '数据结构',
      grants: '权限',
      me: '我的身份',
    }
    const states = {
      all: '全部状态',
      open: '未结束',
      ready: '待认领',
      waiting: '等待依赖',
      claimed: '进行中',
      blocked: '已阻塞',
      completed: '已完成',
      failed: '失败',
      canceled: '已取消',
    }

    // Status ordering matches the task-state filter. Keep this in sync with
    // native.js: the client sorts pages for the legacy host too.
    const TASK_ORDER = ['ready', 'waiting', 'claimed', 'blocked', 'completed', 'failed', 'canceled']
    const TASK_RANK = Object.fromEntries(TASK_ORDER.map((state, index) => [state, index]))
    const SESSION_RANK = 7
    const MESSAGE_RANK = 8
    const effectiveSort = (view, sort) => {
      if (sort === 'status' || sort === 'status-desc') return sort
      if (sort === 'time' || sort === 'latest') return 'time'
      return view === 'tasks' ? 'status' : 'time'
    }
    const rowRoot = (row) => row.first || row.message
    const rowActivity = (row) => row.last?.createdAt || rowRoot(row)?.createdAt || ''
    const rowTime = (row) => {
      const value = Date.parse(rowActivity(row))
      return Number.isFinite(value) ? value : 0
    }
    const statusRankOf = (message) => {
      if (message?.task) return TASK_RANK[message.task.state] ?? 97
      return message?.labels?.kind === 'dsh-session' ? SESSION_RANK : MESSAGE_RANK
    }
    const compareBoardRows = (view, sort) => {
      const mode = effectiveSort(view, sort)
      const statusMode = mode === 'status' || mode === 'status-desc'
      const direction = mode === 'status-desc' ? -1 : 1
      return (a, b) => {
        const aRoot = rowRoot(a)
        const bRoot = rowRoot(b)
        if (statusMode) {
          // Non-task threads stay last in both directions. The status column
          // is for grouping task state, not for mixing ordinary messages in.
          if (Boolean(aRoot?.task) !== Boolean(bRoot?.task)) return aRoot?.task ? -1 : 1
          if (aRoot?.task && bRoot?.task) {
            const byStatus = (statusRankOf(aRoot) - statusRankOf(bRoot)) * direction
            if (byStatus) return byStatus
          } else if (!aRoot?.task && !bRoot?.task) {
            const byKind = statusRankOf(aRoot) - statusRankOf(bRoot)
            if (byKind) return byKind
          }
        }
        if (view === 'inbox') {
          return (
            Date.parse(b.at || 0) - Date.parse(a.at || 0) ||
            String(b.thread || '').localeCompare(String(a.thread || ''))
          )
        }
        if (view === 'tasks') return Number(b.message?.id || 0) - Number(a.message?.id || 0)
        return (
          rowTime(b) - rowTime(a) ||
          Number(b.message?.id || b.first?.id || 0) - Number(a.message?.id || a.first?.id || 0)
        )
      }
    }
    const palette = [
      'var(--dsw-alias-state-business-primary, #416ed6)',
      'var(--dsw-alias-state-success-primary, #138973)',
      'var(--dsw-alias-state-warn-primary, #a36c27)',
      'var(--dsw-alias-state-done-primary, #9155be)',
      'var(--dsw-alias-state-error-primary, #c85862)',
    ]
    const tones = { ready: 0, completed: 1, waiting: 2, claimed: 3, blocked: 4, failed: 4 }
    const glyphs = {
      board: 'M4 4h16v16H4z M9 4v16 M14 9h3 M14 13h3',
      search: 'M17 17l4 4 M18 10.5A7.5 7.5 0 1 1 3 10.5a7.5 7.5 0 0 1 15 0',
      refresh: 'M20 5v6h-6 M4 19v-6h6 M20 11a8 8 0 0 0-14-4 M4 13a8 8 0 0 0 14 4',
      comment: 'M3 5q0-2 2-2h14q2 0 2 2v11q0 2-2 2h-9l-6 4v-4q-1 0-1-2z',
      clip: 'M21 11 12 20A6 6 0 0 1 4 11l9-9a4 4 0 0 1 6 6l-9 9a2 2 0 0 1-3-3l8-8',
      back: 'M20 12H4m7 7-7-7 7-7',
    }
    function icon(name, size = 15) {
      return h(
        'svg',
        {
          width: size,
          height: size,
          viewBox: '0 0 24 24',
          fill: 'none',
          stroke: 'currentColor',
          strokeWidth: 1.8,
          strokeLinejoin: 'round',
          strokeLinecap: 'round',
          'aria-hidden': true,
        },
        h('path', { d: glyphs[name] }),
      )
    }
    const btn = (props, ...content) => h('button', { type: 'button', ...props }, ...content)
    const span = (className, ...children) => h('span', { className }, ...children)
    function select(label, value, pairs, onChange, className) {
      return h(
        'select',
        { 'aria-label': label, title: label, value, onChange: (e) => onChange(e.target.value), className },
        pairs.map(([id, text]) => h('option', { key: id, value: id }, text)),
      )
    }
    function time(iso) {
      if (!iso) return ''
      const d = new Date(iso)
      const today = d.toDateString() === new Date().toDateString()
      return h(
        'time',
        { dateTime: iso, title: d.toLocaleString() },
        d.toLocaleString('zh-CN', {
          ...(today ? {} : { month: '2-digit', day: '2-digit' }),
          hour: '2-digit',
          minute: '2-digit',
          hour12: false,
        }),
      )
    }
    function detail(value, title = '查看完整数据') {
      return h('details', null, h('summary', null, title), h('pre', null, JSON.stringify(value, null, 2)))
    }
    async function read(query, signal) {
      const response = await fetch('api/rs-board.read?' + new URLSearchParams(query), {
        signal,
        cache: 'no-store',
      })
      const data = await response.json()
      if (!response.ok) throw new Error(data.error || '读取 Board 失败')
      return data
    }

    function File({ file }) {
      const [busy, setBusy] = useState(false)
      const [error, setError] = useState('')
      async function download() {
        setBusy(true)
        setError('')
        try {
          const data = await read({ view: 'attachment', id: file.id })
          const bytes = Uint8Array.from(atob(data.data), (c) => c.charCodeAt(0))
          const a = document.createElement('a')
          a.href = URL.createObjectURL(new Blob([bytes], { type: 'application/octet-stream' }))
          a.download = file.name || data.name
          a.click()
          setTimeout(() => URL.revokeObjectURL(a.href), 60000)
        } catch (e) {
          setError(e.message)
        } finally {
          setBusy(false)
        }
      }
      return h(
        Fragment,
        null,
        btn(
          { className: 'file', disabled: busy, onClick: download },
          icon('clip'),
          span('cut', busy ? '下载中…' : file.name),
          span('dim', file.size < 1024 ? file.size + ' B' : Math.ceil(file.size / 1024) + ' KB'),
        ),
        error && span('warn', error),
      )
    }
    const author = (m) => m.author?.name || m.by?.profile || m.author?.handle || m.by?.actor || 'Board'
    const user = (s) =>
      typeof s === 'string'
        ? s
            .split('+')
            .pop()
            .replace(/^local:user:/, '')
        : s?.profile || s?.actor
    const collapse = (value, max = 240) => {
      const text = String(value ?? "").replace(/\s+/g, " ").trim()
      return text.length > max ? text.slice(0, max - 1) + "…" : text
    }
    const colorOf = (name) =>
      palette[Array.from(name).reduce((n, c) => n + c.codePointAt(0), 0) % palette.length]
    const face = (name, color) =>
      h("span", { className: "face", style: { color } }, Array.from(name)[0]?.toUpperCase())
    const arrayOf = (value) => (Array.isArray(value) ? value : [])

    function taskPill(task) {
      if (!task) return null
      return h(
        "span",
        { className: "pill tone", style: { color: palette[tones[task.state]] } },
        h("span", { className: "dot" }),
        states[task.state] || task.state,
      )
    }
    function reactionPill(key, actors) {
      return h(
        "span",
        { key, className: "pill", title: actors.join(", ") },
        { thumbs_up: "👍", heart: "❤️", eyes: "👀", rocket: "🚀" }[key] || key,
        " ",
        actors.length,
      )
    }
    function messagePills(m, row, { list = false, includeTask = true } = {}) {
      const result = []
      if (includeTask && m.task) result.push(taskPill(m.task))
      if (m.task?.for) result.push(span("pill", "@" + user(m.task.for)))
      for (const [key, value] of Object.entries(m.labels || {})) {
        if (key === "board.task") continue
        result.push(h("span", { className: "pill", key }, key + "=" + String(value)))
      }
      for (const [key, actors] of Object.entries(m.reactions || {})) {
        result.push(reactionPill(key, actors))
      }
      if (list) {
        if ((m.attachments || []).length) {
          result.push(span("pill", icon("clip", 12), (m.attachments || []).length + " 个附件"))
        }
        if (row?.replies > 0) result.push(span("pill", icon("comment", 12), row.replies + " 条回复"))
        if (row?.unread > 0) result.push(span("pill", row.unread + " 条未读"))
      }
      return result
    }

    function MessageTableRow({ view, item, row, open }) {
      const m = item
      const name = author(m)
      const files = m.attachments || []
      const end = row?.last
      const title = m.deleted
        ? "消息已删除"
        : collapse(m.text) || (files.length ? files[0].name : "结构化消息")
      const pills = messagePills(m, row, { list: true, includeTask: false })
      if (end && end.id !== m.id) {
        pills.push(
          h(
            "span",
            { className: "reply cut", key: "reply" },
            "↳ " + author(end) + " · " + collapse(end.text || "附件"),
          ),
        )
      }
      return btn(
        { className: "trow message-row", onClick: () => open((row.first && row.thread) || m.re || m.id) },
        h(
          "span",
          { className: "td col-status" },
          m.task
            ? taskPill(m.task)
            : span(
                "pill muted",
                m.labels?.kind === "dsh-session" ? "会话" : "消息",
              ),
        ),
        h(
          "span",
          { className: "td col-subject" },
          h(
            "span",
            { className: "title-line" },
            row?.unread > 0 &&
              h("span", { className: "dot", style: { color: "var(--blue)" }, title: "未读" }),
            h("span", { className: "title cut", title: String(m.text || "") }, title),
          ),
          pills.length > 0 && h("span", { className: "sub" }, ...pills),
        ),
        h(
          "span",
          { className: "td col-owner" },
          h(
            "span",
            { className: "owner-cell" },
            h(
              "span",
              { className: "author-cell" },
              face(name, colorOf(name)),
              h("span", { className: "who cut" }, name),
            ),
            h("span", { className: "channel cut" }, "# " + m.channel),
          ),
        ),
        h(
          "span",
          { className: "td col-time" },
          h("span", { className: "dim" }, time(end?.createdAt || m.createdAt)),
          h("span", { className: "dim" }, "#" + m.id),
        ),
      )
    }

    function MessageTable({ view, rows, open, sort, onSort }) {
      const effective = effectiveSort(view, sort)
      const columns =
        view === "tasks"
          ? [
              ["状态", "status"],
              ["任务", "subject"],
              ["作者 / 频道", "owner"],
              ["时间", "time"],
            ]
          : view === "inbox"
            ? [
                ["状态", "status"],
                ["消息", "subject"],
                ["作者 / 频道", "owner"],
                ["时间", "time"],
              ]
            : [
                ["状态", "status"],
                ["主题", "subject"],
                ["作者 / 频道", "owner"],
                ["时间", "time"],
              ]
      const statusMark = effective === "status" ? " ↑" : effective === "status-desc" ? " ↓" : ""
      return h(
        "div",
        { className: "table table-" + view },
        h(
          "div",
          { className: "thead" },
          columns.map(([label, cls]) =>
            cls === "status"
              ? h(
                  "span",
                  { key: cls, className: "th col-status" },
                  h(
                    "button",
                    {
                      type: "button",
                      className: "sorthead" + (effective.startsWith("status") ? " active" : ""),
                      onClick: () => onSort(effective === "status" ? "status-desc" : "status"),
                      title: "按状态排序（再点切换正序/倒序）",
                      "aria-label": "按状态排序",
                    },
                    label + statusMark,
                  ),
                )
              : h("span", { key: cls, className: "th col-" + cls }, label),
          ),
        ),
        rows.map((row, i) =>
          h(MessageTableRow, {
            key: row.cursor || row.thread || row.message?.id || row.first?.id || i,
            view,
            item: row.first || row.message,
            row,
            open,
          }),
        ),
      )
    }

    function ThreadMessageRow({ message: m }) {
      const name = author(m)
      const files = m.attachments || []
      const pills = messagePills(m, null)
      return h(
        "div",
        { className: "thread-row" },
        h(
          "span",
          { className: "td thread-meta" },
          face(name, colorOf(name)),
          h(
            "span",
            { className: "thread-author" },
            h("span", { className: "who cut" }, name),
            h("span", { className: "channel cut" }, "# " + m.channel),
            h("span", { className: "dim" }, time(m.createdAt)),
            h("span", { className: "dim" }, "#" + m.id),
          ),
        ),
        h(
          "span",
          { className: "td thread-content" },
          h("span", { className: "body" }, m.deleted ? "消息已删除" : m.text || (files.length ? "" : "结构化消息")),
          pills.length > 0 && h("span", { className: "tags" }, ...pills),
          files.map((file) => h(File, { file, key: file.id })),
          m.task &&
            h(
              "div",
              { className: "dim" },
              [
                m.task.claim?.actor && "认领人 " + user(m.task.claim.actor),
                m.task.needs?.length && "依赖 " + m.task.needs.map((x) => "#" + x).join("、"),
                m.task.result && "结果 " + m.task.result,
                (m.task.blocked?.reason || m.task.reason) &&
                  "原因 " + (m.task.blocked?.reason || m.task.reason),
              ]
                .filter(Boolean)
                .join(" · "),
            ),
          (m.blocks || []).map((b, i) => h("pre", { key: i }, JSON.stringify(b, null, 2))),
          (m.links || []).map((link, i) =>
            h("pre", { key: i }, typeof link === "string" ? link : JSON.stringify(link, null, 2)),
          ),
          detail(m),
        ),
      )
    }

    function ThreadTable({ messages }) {
      return h(
        "div",
        { className: "table thread-table" },
        h(
          "div",
          { className: "thead" },
          h("span", { className: "th" }, "作者"),
          h("span", { className: "th" }, "消息"),
        ),
        messages.map((message) => h(ThreadMessageRow, { key: message.id, message })),
      )
    }

    function recordColumns(view, go, open) {
      const channelLink = (item) =>
        item.channel
          ? btn(
              {
                className: "link",
                onClick: (event) => {
                  event.stopPropagation()
                  go({ view: "threads", channel: item.channel })
                },
              },
              "查看频道",
            )
          : null
      const threadLink = (item) => {
        const id = item.message?.re || item.message?.id || item.thread || item.re
        return id
          ? btn(
              {
                className: "link",
                onClick: (event) => {
                  event.stopPropagation()
                  open(id)
                },
              },
              "查看讨论",
            )
          : null
      }
      switch (view) {
        case "channels":
          return [
            { cls: "path", label: "频道", render: (item) => h("span", { className: "channel cut" }, "# " + item.path) },
            { cls: "threads", label: "主题", render: (item) => String(item.threads ?? "") },
            { cls: "messages", label: "消息", render: (item) => String(item.messages ?? "") },
          ]
        case "actors":
          return [
            {
              cls: "name",
              label: "成员",
              render: (item) => {
                const name = item.name || item.handle || "成员"
                return h(
                  "span",
                  { className: "author-cell" },
                  face(name, colorOf(name)),
                  h("span", { className: "cut" }, name),
                )
              },
            },
            { cls: "handle", label: "句柄", render: (item) => (item.handle ? "@" + item.handle : "") },
            { cls: "kind", label: "类型", render: (item) => (item.kind === "person" ? "用户" : "Agent") },
          ]
        case "follows":
          return [
            { cls: "type", label: "类型", render: (item) => (item.channel ? "频道" : "主题") },
            {
              cls: "target",
              label: "目标",
              render: (item) =>
                h(
                  "span",
                  { className: "row-actions" },
                  h("span", { className: "cut" }, item.channel ? "# " + item.channel : "#" + (item.thread || "")),
                  channelLink(item),
                  threadLink(item),
                ),
            },
            { cls: "time", label: "时间", render: (item) => time(item.at) },
          ]
        case "schedules":
          return [
            {
              cls: "channel",
              label: "频道",
              render: (item) => h("span", { className: "channel cut" }, "# " + item.channel),
            },
            {
              cls: "content",
              label: "内容",
              render: (item) =>
                h(
                  "span",
                  { className: "row-actions" },
                  h("span", { className: "cut" }, collapse(item.text)),
                  channelLink(item),
                  threadLink(item),
                ),
            },
            { cls: "next", label: "下次", render: (item) => time(item.next || item.first) },
          ]
        case "events":
          return [
            { cls: "type", label: "类型", render: (item) => collapse(item.type, 80) },
            {
              cls: "channel",
              label: "频道",
              render: (item) =>
                item.message?.channel || item.payload?.channel
                  ? "# " + (item.message?.channel || item.payload?.channel)
                  : "",
            },
            {
              cls: "content",
              label: "内容",
              render: (item) =>
                h(
                  "span",
                  { className: "row-actions" },
                  h(
                    "span",
                    { className: "cut" },
                    collapse(item.message?.text || item.payload?.text || item.description || ""),
                  ),
                  channelLink(item),
                  threadLink(item),
                ),
            },
            { cls: "time", label: "时间", render: (item) => time(item.createdAt) },
          ]
        case "watchers":
          return [
            { cls: "owner", label: "所有者", render: (item) => collapse(item.owner || "", 80) },
            {
              cls: "watch",
              label: "监听器",
              render: (item) => collapse(JSON.stringify(item.watch || item), 160),
            },
            { cls: "hash", label: "哈希", render: (item) => collapse(item.hash || "", 12) },
          ]
        case "schemas":
          return [
            { cls: "name", label: "名称", render: (item) => collapse(item.name || item.id || "") },
            { cls: "version", label: "版本", render: (item) => String(item.version ?? "") },
            { cls: "source", label: "来源", render: (item) => (item.builtIn ? "内置" : "自定义") },
            { cls: "desc", label: "描述", render: (item) => collapse(item.description || "") },
          ]
        case "grants":
          return [
            { cls: "id", label: "ID", render: (item) => collapse(item.id || "") },
            {
              cls: "principals",
              label: "主体",
              render: (item) =>
                collapse(
                  arrayOf(item.principals)
                    .map((person) => person.handle || person.kind || JSON.stringify(person))
                    .join(" · "),
                  160,
                ),
            },
            { cls: "can", label: "权限", render: (item) => collapse(JSON.stringify(item.can || {}), 120) },
          ]
        case "me":
          return [
            { cls: "name", label: "名称", render: (item) => collapse(item.name || "") },
            { cls: "handle", label: "句柄", render: (item) => (item.handle ? "@" + item.handle : "") },
            { cls: "kind", label: "类型", render: (item) => (item.kind === "person" ? "用户" : "Agent") },
            { cls: "actor", label: "主体", render: (item) => collapse(item.actor || item.principal || "") },
          ]
        case "syncs":
          return [
            {
              cls: "source",
              label: "同步源",
              render: (item) => collapse(item.key || item.platform || JSON.stringify(item)),
            },
          ]
        default:
          return [
            {
              cls: "source",
              label: views[view] || "数据",
              render: (item) => collapse(item.name || item.thread || item.id || JSON.stringify(item)),
            },
          ]
      }
    }

    function RecordTable({ view, rows, go, open }) {
      const [expanded, setExpanded] = useState("")
      const columns = recordColumns(view, go, open)
      const withDetail = view !== "channels"
      return h(
        "div",
        { className: "table table-" + view },
        h(
          "div",
          { className: "thead" },
          columns.map((column) => h("span", { key: column.cls, className: "th col-" + column.cls }, column.label)),
          withDetail && h("span", { className: "th col-more" }, "详情"),
        ),
        rows.map((item, index) => {
          const key = String(item.cursor || item.thread || item.id || item.path || item.handle || index)
          const isExpanded = expanded === key
          const clickable = view === "channels"
          return h(
            Fragment,
            { key },
            h(
              "div",
              {
                className: "trow" + (clickable ? " clickable" : ""),
                ...(clickable
                  ? {
                      role: "button",
                      tabIndex: 0,
                      onClick: () => go({ view: "threads", channel: item.path }),
                      onKeyDown: (event) => {
                        if (event.key === "Enter" || event.key === " ") {
                          event.preventDefault()
                          go({ view: "threads", channel: item.path })
                        }
                      },
                    }
                  : {}),
              },
              columns.map((column) =>
                h("span", { key: column.cls, className: "td col-" + column.cls }, column.render(item)),
              ),
              withDetail &&
                h(
                  "span",
                  { className: "td col-more" },
                  btn(
                    {
                      className: "link",
                      onClick: (event) => {
                        event.stopPropagation()
                        setExpanded(isExpanded ? "" : key)
                      },
                    },
                    isExpanded ? "收起" : "详情",
                  ),
                ),
            ),
            isExpanded && h("div", { className: "tdetail" }, h("pre", null, JSON.stringify(item, null, 2))),
          )
        }),
      )
    }

    function rowsOf(data, q) {
      if (!data) return []
      if (q.view === 'me') return [data]
      const rows = data[q.view] || data.items || []
      if (q.view === 'syncs') return data.sources || []
      if (q.view === 'threads' || q.view === 'tasks' || q.view === 'inbox') {
        return [...rows].sort(compareBoardRows(q.view, q.sort))
      }
      return q.view === 'events' && q.kind !== 'history' ? [...rows].reverse() : rows
    }
    function nextPage(data, q) {
      if (!data) return
      if (q.view === 'tasks') return data.tasks?.length === 50 ? data.cursor : null
      if (q.view === 'events' && q.kind === 'history')
        return data.cursor !== (q.cursor || '0') ? data.cursor : null
      return data.older || data.next
    }

    function BoardPanel({ useTabInfo }) {
      const { tab } = useTabInfo()
      const [query, setQuery] = useState({ view: 'threads' })
      const [pages, setPages] = useState([])
      const [thread, setThread] = useState('')
      const [search, setSearch] = useState('')
      const [channels, setChannels] = useState([])
      const [status, setStatus] = useState(null)
      const [response, setResponse] = useState({})
      const [refresh, setRefresh] = useState(0)
      const [busy, setBusy] = useState(false)
      const [auto, setAuto] = useState(true)
      const [failure, setFailure] = useState('')
      const scroll = useRef(null)
      const restore = useRef(0)
      const { view, channel } = query
      const key = JSON.stringify(thread ? { view: 'thread', id: thread } : query)
      const data = response.key === key ? response.data : null
      const rows = thread ? [] : rowsOf(data, query)
      const activeSort = effectiveSort(view, query.sort)
      const next = !thread && nextPage(data, query)

      function go(q) {
        setPages([])
        setSearch(q.text || '')
        setThread('')
        setQuery(q)
        restore.current = 0
      }
      function open(id) {
        restore.current = scroll.current.scrollTop
        setThread(String(id))
        scroll.current.scrollTop = 0
      }
      function page(cursor) {
        if (cursor) {
          setPages([...pages, query])
          setQuery({ ...query, cursor })
        } else {
          setQuery(pages.at(-1))
          setPages(pages.slice(0, -1))
        }
        restore.current = 0
        scroll.current.scrollTop = 0
      }
      function changeSort(value) {
        setPages([])
        setQuery({ ...query, sort: value, cursor: '' })
        restore.current = 0
        if (scroll.current) scroll.current.scrollTop = 0
      }
      useEffect(() => {
        if (!thread && data && scroll.current) {
          scroll.current.scrollTop = restore.current
          restore.current = 0
        }
      }, [thread, !!data, key])
      useEffect(() => {
        const text = search.trim()
        if (view !== 'threads' || text === (query.text || '')) return
        const timer = setTimeout(() => {
          setPages([])
          setQuery({ ...query, text, cursor: '' })
        }, 260)
        return () => clearTimeout(timer)
      }, [search, query])
      useEffect(() => {
        if (!tab.visible) return
        const controller = new AbortController()
        const signal = AbortSignal.any([controller.signal, tab.signal])
        let timer,
          loading = false,
          round = 0
        const current = JSON.parse(key)
        async function load() {
          clearTimeout(timer)
          if (signal.aborted || loading || document.hidden) return
          loading = true
          if (!round) setBusy(true)
          try {
            const result = await read(current, signal)
            if (signal.aborted) return
            setResponse({ key, data: result, time: new Date() })
            setFailure('')
            if (round++ % 6 === 0) {
              const info = await read({ view: 'status' }, signal)
              if (!signal.aborted) setStatus(info)
              if (['threads', 'tasks', 'events', 'schedules'].includes(current.view)) {
                const names = []
                let cursor = ''
                do {
                  const page = await read({ view: 'channels', cursor }, signal)
                  names.push(...page.channels.map((c) => c.path))
                  cursor = page.next
                } while (cursor && !signal.aborted)
                if (!signal.aborted) setChannels(names)
              }
            }
          } catch (e) {
            if (!signal.aborted) setFailure(e.message)
          } finally {
            loading = false
            if (!signal.aborted) {
              setBusy(false)
              if (auto && round) timer = setTimeout(load, 5000)
            }
          }
        }
        setFailure('')
        load()
        document.addEventListener('visibilitychange', load)
        return () => {
          controller.abort()
          clearTimeout(timer)
          document.removeEventListener('visibilitychange', load)
        }
      }, [key, refresh, auto, tab.visible, tab.signal])

      const primary = Object.keys(views).slice(0, 3)
      const refreshButton = btn(
        { onClick: () => setRefresh((n) => n + 1), disabled: busy, title: '刷新', 'aria-label': '刷新' },
        icon('refresh', 16),
      )
      const filter = (label, field, opts) =>
        select(label, query[field] || opts[0][0], opts, (value) =>
          go({ ...query, cursor: '', [field]: value }),
        )
      const sortOptions =
        view === 'tasks'
          ? [
              ['status', '状态优先'],
              ['status-desc', '状态倒序'],
              ['time', '最新任务'],
            ]
          : [
              ['time', '最新活动'],
              ['status', '状态优先'],
              ['status-desc', '状态倒序'],
            ]
      const hasChannel = ['threads', 'tasks', 'events', 'schedules'].includes(view)
      const isExtra = !primary.includes(view)
      return h(
        'section',
        { className: 'rsb', 'aria-label': 'Board' },
        thread
          ? h(
              'div',
              { className: 'bar' },
              btn({ onClick: () => setThread(''), title: '返回' + views[view] }, icon('back'), '返回'),
              h('strong', null, '讨论 #' + thread),
              span('grow'),
              span('dim', data && data.replies.length + ' 条回复'),
              refreshButton,
            )
          : h(
              'div',
              { className: 'bar' },
              primary.map((v) =>
                btn(
                  {
                    key: v,
                    className: view === v ? 'active' : '',
                    'aria-pressed': view === v,
                    onClick: () => go({ view: v, channel: v !== 'inbox' ? channel || '' : '' }),
                  },
                  views[v],
                ),
              ),
              select(
                '更多视图',
                isExtra ? view : '',
                [['', '更多'], ...Object.entries(views).slice(3)],
                (v) => v && go({ view: v }),
                isExtra ? 'active' : '',
              ),
              span('grow'),
              refreshButton,
            ),
        !thread &&
          (hasChannel || view === 'inbox') &&
          h(
            'div',
            { className: 'tools' },
            hasChannel &&
              filter('频道', 'channel', [['', '全部频道'], ...channels.map((c) => [c, '# ' + c])]),
            view === 'threads' &&
              h(
                'label',
                { className: 'search' },
                icon('search'),
                h('input', {
                  type: 'search',
                  placeholder: '搜索消息',
                  value: search,
                  'aria-label': '搜索消息',
                  onChange: (e) => setSearch(e.target.value),
                }),
              ),
            view === 'tasks' && filter('任务状态', 'state', Object.entries(states)),
            view === 'events' &&
              filter('事件范围', 'kind', [
                ['latest', '最新事件'],
                ['history', '历史事件'],
              ]),
            view === 'inbox' &&
              filter('收件状态', 'kind', [
                ['all', '全部'],
                ['unread', '未读'],
                ['read', '已读'],
                ['snoozed', '已稍后提醒'],
              ]),
            (view === 'threads' || view === 'tasks' || view === 'inbox') &&
              filter('排序', 'sort', sortOptions),
          ),
        h(
          'div',
          { className: 'scroll', ref: scroll },
          failure &&
            h(
              'div',
              { className: 'warn', role: 'alert' },
              failure,
              btn({ onClick: () => setRefresh((n) => n + 1) }, '重试'),
            ),
          !data &&
            !failure &&
            h(
              'div',
              { className: 'empty' },
              status ? '读取中…' : '正在读取 Board…',
            ),
          data &&
            thread &&
            h(
              Fragment,
              null,
              h(ThreadTable, { messages: [data.message, ...(data.replies || [])] }),
              data.schedules?.length > 0 &&
                h(RecordTable, { view: 'schedules', rows: data.schedules, go, open }),
            ),
          data &&
            !thread &&
            h(
              Fragment,
              null,
              rows.length > 0 &&
                (view === 'threads' || view === 'tasks' || view === 'inbox'
                  ? h(MessageTable, { view, rows, open, sort: activeSort, onSort: changeSort })
                  : h(RecordTable, { view, rows, go, open })),
              !rows.length &&
                h(
                  'div',
                  { className: 'empty' },
                  icon('board', 26),
                  query.text
                    ? '没有匹配的消息'
                    : view === 'threads'
                      ? channel
                        ? '这个频道还没有消息'
                        : '这个板上还没有消息'
                      : '暂无' + views[view],
                  (channel || query.text || query.state || query.kind) &&
                    btn({ onClick: () => go({ view }) }, '清除筛选'),
                ),
              (next || pages.length > 0) &&
                h(
                  'div',
                  { className: 'paging' },
                  btn({ disabled: !pages.length, onClick: () => page() }, '上一页'),
                  '第 ' + (pages.length + 1) + ' 页',
                  btn({ disabled: !next, onClick: () => page(next) }, '下一页'),
                ),
            ),
        ),
        h(
          'footer',
          null,
          h('span', {
            className: 'dot',
            style: {
              color: failure
                ? 'var(--dsw-alias-state-error-primary, #cf7856)'
                : data
                  ? 'var(--dsw-alias-state-success-primary, #17a472)'
                  : 'var(--dsw-alias-state-idle-primary, #9198a3)',
            },
          }),
          h(
            'span',
            { className: 'cut', title: status?.native ? 'DSH 原生 Board' : undefined },
            failure
              ? '连接异常'
              : status
                ? (status.native ? 'DSH Board' : status.managed ? '本机 Board' : 'Board') +
                  (status.profile ? ' · ' + status.profile : '')
                : 'Board',
          ),
          span('grow'),
          data && time(response.time),
          btn(
            { onClick: () => setAuto(!auto), 'aria-pressed': auto, title: '每 5 秒自动刷新' },
            auto ? '自动刷新' : '已暂停',
          ),
        ),
      )
    }

    function Logo() {
      return h(
        'span',
        { style: { color: 'var(--dsw-alias-state-business-primary, #4678ee)', display: 'inline-flex' } },
        icon('board', 20),
      )
    }
    return {
      inject: ['slots', 'sidebarRightTabs', 'sidebarRight'],
      apply(ctx) {
        ctx.effect(() => {
          const tag = document.createElement('style')
          tag.dataset.plugin = 'dsh-rs-board'
          tag.dataset.pluginCss = 'dsh-rs-board/board.css'
          tag.textContent = styles
          document.head.appendChild(tag)
          return () => tag.remove()
        })
        ctx.effect(() =>
          ctx.sidebarRightTabs.register({
            id: 'dsh-rs-board',
            kind: 'rs-board',
            title: () => 'Board',
            guide: [
              {
                id: 'board',
                order: 15,
                title: () => 'Board',
                description: () => 'DSH 会话、任务与消息',
                icon: Logo,
              },
            ],
          }),
        )
        ctx.effect(() =>
          ctx.slots.inject('sidebar.right.pane.tab', () =>
            ctx.slots.register(
              {
                name: 'sidebar.right.pane.tab',
                key: 'dsh-rs-board',
              },
              BoardPanel,
            ),
          ),
        )
        ctx.effect(() =>
          ctx.slots.inject('conversation.session.header.utilities', () =>
            ctx.slots.register(
              {
                name: 'conversation.session.header.utilities',
                id: 'rs-board',
                order: 60,
              },
              () =>
                btn(
                  {
                    className: 'rsb-launch',
                    title: '打开 Board',
                    'aria-label': '打开 Board',
                    onClick: () => ctx.sidebarRight.openTab('rs-board'),
                  },
                  icon('board', 16),
                  'Board',
                ),
            ),
          ),
        )
      },
    }
  },
})
