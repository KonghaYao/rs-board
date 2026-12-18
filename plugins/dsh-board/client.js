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
.rsb .item {display:block;width:100%;padding:15px 18px;border-bottom:.5px solid var(--line);border-radius:0;text-align:start;overflow-wrap:anywhere}
.rsb .meta,.rsb footer,.rsb .dim,.rsb .tags {font-size:12px;color:var(--muted)}
.rsb .meta {line-height:1.5;gap:7px}
.rsb .who {color:var(--ink);font-weight:550}
.rsb .face {flex:none;display:grid;place-items:center;border-radius:50%;width:23px;height:23px;font-size:11px;font-weight:650;background:color-mix(in srgb,currentColor 12%,transparent)}
.rsb .channel {color:var(--blue);max-width:43%}
.rsb .body {display:block;white-space:pre-wrap;word-break:break-word;font-size:var(--dsh-content-font-size,14px);line-height:1.65;margin:7px 0 0;user-select:text}
.rsb .preview {display:-webkit-box;-webkit-line-clamp:4;-webkit-box-orient:vertical;overflow:hidden}
.rsb .reply {border-left:2px solid var(--line);padding-left:9px;margin:9px 0 0;color:var(--muted);font-size:12px;display:block}
.rsb .tags {flex-wrap:wrap;gap:5px;margin-top:9px}
.rsb .pill {background:var(--wash);border-radius:5px;display:inline-flex;align-items:center;gap:4px;padding:2px 6px;font-size:12px;max-width:100%;overflow-wrap:anywhere}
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
 .rsb .item,.rsb .tools {padding:12px}
 .rsb .bar select {width:54px}
 .rsb .bar select.active {width:76px}
 .rsb .bar .active:after {bottom:-4px}
 .rsb .meta {gap:5px}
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
    function Message({ message: m, row, open }) {
      const name = author(m),
        task = m.task,
        replies = row?.replies,
        end = row?.last
      const color = palette[Array.from(name).reduce((n, c) => n + c.codePointAt(0), 0) % palette.length]
      const tags = Object.entries(m.labels || {}).filter(([key]) => key !== 'board.task')
      const files = m.attachments || []
      const content = [
        span(
          'meta',
          h('span', { className: 'face', style: { color } }, Array.from(name)[0]?.toUpperCase()),
          span('who cut', name),
          span('channel cut', '# ', m.channel),
          span('grow'),
          row?.unread > 0 && h('span', { className: 'dot', style: { color: 'var(--blue)' }, title: '未读' }),
          time(m.createdAt),
          span('dim', '#' + m.id),
        ),
        span(
          'body' + (open ? ' preview' : ''),
          m.deleted ? '消息已删除' : m.text || (files.length ? '' : '结构化消息'),
        ),
        span(
          'tags',
          task &&
            h(
              'span',
              { className: 'pill tone', style: { color: palette[tones[task.state]] } },
              span('dot'),
              states[task.state] || task.state,
            ),
          task?.for && span('pill', '@' + user(task.for)),
          tags.map(([key, value]) => h('span', { className: 'pill', key }, key + '=' + String(value))),
          Object.entries(m.reactions || {}).map(([key, actors]) =>
            h(
              'span',
              { key, className: 'pill', title: actors.join(', ') },
              { thumbs_up: '👍', heart: '❤️', eyes: '👀', rocket: '🚀' }[key] || key,
              ' ',
              actors.length,
            ),
          ),
          open && files.length > 0 && span('pill', icon('clip', 12), files.length + ' 个附件'),
          replies > 0 && span('pill', icon('comment', 12), replies + ' 条回复'),
          row?.unread > 0 && span('pill', row.unread + ' 条未读'),
        ),
      ]
      if (open)
        return btn(
          { className: 'item', onClick: () => open((row.first && row.thread) || m.re || m.id) },
          ...content,
          end && end.id !== m.id && span('reply cut', author(end) + ' · ' + (end.text || '附件')),
        )
      return h(
        'article',
        { className: 'item' },
        ...content,
        files.map((file) => h(File, { file, key: file.id })),
        task &&
          h(
            'div',
            { className: 'dim' },
            [
              task.claim?.actor && '认领人 ' + user(task.claim.actor),
              task.needs?.length && '依赖 ' + task.needs.map((x) => '#' + x).join('、'),
              task.result && '结果 ' + task.result,
              (task.blocked?.reason || task.reason) &&
                '原因 ' + (task.blocked?.reason || task.reason),
            ]
              .filter(Boolean)
              .join(' · '),
          ),
        (m.blocks || []).map((b, i) => h('pre', { key: i }, JSON.stringify(b, null, 2))),
        (m.links || []).map((link, i) =>
          h('pre', { key: i }, typeof link === 'string' ? link : JSON.stringify(link, null, 2)),
        ),
        detail(m),
      )
    }

    function Record({ view, item, go, open }) {
      if (view === 'inbox' || view === 'threads' || view === 'tasks') {
        return h(Message, { message: item.first || item.message, row: item, open })
      }
      if (view === 'channels')
        return btn(
          { className: 'item', onClick: () => go({ view: 'threads', channel: item.path }) },
          span(
            'line',
            span('channel cut', '# ' + item.path),
            span('grow'),
            span('dim', item.threads + ' 个主题 · ' + item.messages + ' 条消息'),
          ),
        )
      const title =
        item.type || item.name || item.channel || item.handle || item.key || item.id || item.thread
      const description =
        item.text ||
        item.description ||
        item.message?.text ||
        item.platform ||
        item.actor?.name ||
        item.principals?.map((person) => person.handle || person.kind).join(' · ') ||
        (item.handle ? '@' + item.handle : '')
      return h(
        'article',
        { className: 'item' },
        h(
          'div',
          { className: 'line' },
          h('strong', { className: 'cut' }, String(title || views[view])),
          span('grow'),
          span('dim', time(item.next || item.createdAt || item.at)),
        ),
        description && h('div', { className: 'body' }, String(description)),
        item.attachments?.map((file) => h(File, { file, key: file.id })),
        item.channel &&
          btn(
            { className: 'channel', onClick: () => go({ view: 'threads', channel: item.channel }) },
            '查看频道',
          ),
        (item.message?.id || item.thread) &&
          btn(
            {
              className: 'channel',
              onClick: () => open(item.message?.re || item.message?.id || item.thread),
            },
            '查看讨论',
          ),
        detail(item),
      )
    }

    function rowsOf(data, q) {
      if (!data) return []
      if (q.view === 'me') return [data]
      const rows = data[q.view] || data.items || []
      if (q.view === 'syncs') return data.sources || []
      return q.view === 'threads' || (q.view === 'events' && q.kind !== 'history')
        ? [...rows].reverse()
        : rows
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
              status ? '读取中…' : '正在连接 Board，首次使用可能需要从 GitHub 下载 vb…',
            ),
          data &&
            thread &&
            h(
              Fragment,
              null,
              h(Message, { message: data.message }),
              data.replies.map((m) => h(Message, { key: m.id, message: m })),
              data.schedules?.map((item) => h(Record, { view: 'schedules', key: item.id, item, go, open })),
            ),
          data &&
            !thread &&
            h(
              Fragment,
              null,
              !rows.length &&
                view === 'threads' &&
                !query.text &&
                !channel &&
                h(
                  'div',
                  { className: 'item' },
                  h(
                    'span',
                    { className: 'dim' },
                    '把下面的 API 地址交给使用 vb 的 Agent，收到第一条消息后这里会自动更新。',
                  ),
                  h('pre', null, status?.url || 'http://127.0.0.1:4100/api/board'),
                ),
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
              rows.map((item, i) =>
                h(Record, {
                  key: item.cursor || item.thread || item.message?.id || item.id || item.path || i,
                  view,
                  item,
                  go,
                  open,
                }),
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
            { className: 'cut', title: status?.url },
            failure
              ? '连接异常'
              : status
                ? (status.managed ? '本机 Board' : new URL(status.url).host) +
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
                description: () => '消息、任务与频道',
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
