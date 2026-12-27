// Optional browser controls. Forms and links work without this script.
(() => {
  const one = selector => document.querySelector(selector)
  const profile = JSON.parse(one('meta[name="inspect-profile"]').content)
  const base = one('meta[name="inspect-base"]').content
  const headers = { 'x-inspect-token': one('meta[name="inspect-token"]').content }
  if (profile) {
    headers['x-board-profile'] = typeof profile === 'string' ? profile :
      profile.name + ';avatar=' + JSON.stringify(profile.avatar)
  }
  const thread = one('aside input[name=re]')?.value
  const actor = one('meta[name="inspect-actor"]').content
  const delay = ms => new Promise(resolve => setTimeout(resolve, ms))
  const request = async (path, options) => {
    const response = await fetch(base + '/board' + path, { headers, ...options })
    if (!response.ok) throw Error(String(response.status))
    return response.json()
  }
  const feeds = ['main .feed', 'aside .feed']
  const bottom = node => node.scrollTop = node.scrollHeight
  for (const selector of feeds) {
    const feed = one(selector)
    if (!feed || !one(selector.split(' ')[0] + ' .composer')) continue
    const target = feed.querySelector('.focus')
    if (target) target.scrollIntoView({ block: 'center' })
    else bottom(feed)
  }
  document.addEventListener('keydown', event => {
    if (event.isComposing) return
    const target = event.target
    if ((event.metaKey || event.ctrlKey) && ['k', 'p'].includes(event.key.toLowerCase())) {
      event.preventDefault()
      if (!one('nav').offsetWidth) location.hash = 'nav'
      one('.search input').focus()
    }
    if (event.key === 'Escape' && !target.matches('input,textarea,select')) {
      if (location.hash === '#nav') location.hash = 'root'
      else one('aside .end a')?.click()
    }
    if (event.key === 'Enter' && !event.shiftKey && target.matches('.composer textarea[name=text]')) {
      event.preventDefault()
      target.form.requestSubmit(target.form.querySelector('.send'))
    }
  })
  let lastTyping = 0
  const reply = one('aside .composer textarea')
  async function typing() {
    const hint = document.createElement('small')
    hint.setAttribute('role', 'status')
    hint.className = 'typing'
    one('aside .composer').before(hint)
    let after
    while (document.body.isConnected) {
      if (document.hidden) { await delay(2000); continue }
      try {
        const page = await request('/typing' + (after ? '?after=' + encodeURIComponent(after) + '&wait=10' : ''))
        after = page.cursor
        hint.textContent = page.typing
          .filter(item => item.thread === thread && item.actor.id !== actor)
          .map(item => item.actor.handle + ' · ' + (item.status || 'typing…')).join(', ')
        await delay(500)
      } catch {
        hint.textContent = ''
        await delay(5000)
      }
    }
  }
  if (reply) typing()
  reply?.addEventListener('input', () => {
    if (Date.now() - lastTyping < 3000) return
    lastTyping = Date.now()
    request('/messages/' + encodeURIComponent(thread) + '/typing', {
      method: 'POST', body: '{"lease":6}', headers: { ...headers, 'content-type': 'application/json' }
    }).catch(() => {})
  })
  // Read only the feeds and sidebar links back from a new page. Replacing
  // the composer would lose drafts, file selections and keyboard focus.
  let dirty = false
  const status = document.createElement('small')
  const refresh = one('main a[title=Refresh]')
  refresh?.before(status)
  async function watch() {
    let after
    while (document.body.isConnected) {
      if (document.hidden) { await delay(2000); continue }
      try {
        const changes = await request('/events?' + (after ? 'after=' + encodeURIComponent(after) + '&wait=12' : 'wait=0'))
        if (after && changes.events.length) dirty = true
        after = changes.cursor
        if (dirty && !one('.feed details[open]') && !one('.feed :focus')) {
          const response = await fetch(location.href)
          if (!response.ok) throw Error(String(response.status))
          const html = new DOMParser().parseFromString(await response.text(), 'text/html')
          for (const selector of [...feeds, 'nav .scroll']) {
            const previous = one(selector)
            const next = html.querySelector(selector)
            if (!previous || !next || previous.matches('nav .scroll:has(:focus, details[open])')) continue
            if (previous.matches('.feed') && previous.querySelector('details[open], :focus')) continue
            const position = previous.scrollTop
            const follow = previous.scrollHeight - previous.clientHeight - position < 60
            previous.replaceWith(next)
            if (follow && selector !== 'nav .scroll') bottom(next)
            else next.scrollTop = position
          }
          dirty = false
        }
        status.textContent = dirty ? '● new' : '● live'
        await delay(600)
      } catch {
        status.textContent = 'offline'
        await delay(5000)
      }
    }
  }
  // Board events do not describe project edits. Preserve open drafts and
  // leave the refresh link available for fetching the latest project version.
  if (refresh && !one('.projects') && !location.pathname.startsWith(base + '/settings')) watch()
})()
