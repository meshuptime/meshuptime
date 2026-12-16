// The server owns the content. A digest is only a signal to fetch the same page again.
(() => {
  const endpoint = document.querySelector('link[rel="mu-events"]')?.href
  if (!endpoint) return
  if (!window.EventSource || !window.fetch || !window.DOMParser) {
    setTimeout(() => location.reload(), 60000)
    return
  }
  let busy = false
  let queued = false
  let timer
  let polling
  // Keep a visitor's place in a timeline or daily history when another service changes.
  const replaceMain = (current, main) => {
    const focused = document.activeElement
    const positions = []
    let focus
    for (const old of current.querySelectorAll('details[id]')) {
      if (!old.open && !old.contains(focused)) continue
      const replacement = main.ownerDocument.getElementById(old.id)
      if (replacement?.localName !== 'details') continue
      replacement.open = old.open
      const list = old.querySelector('.day-list')
      const days = replacement.querySelector('.day-list')
      if (days && list?.scrollTop) positions.push([days, list.scrollTop])
      if (focused === list) focus = days
      if (focused === old.querySelector('summary')) focus = replacement.querySelector('summary')
    }
    current.replaceWith(main)
    for (const [days, top] of positions) days.scrollTop = top
    focus?.focus({ preventScroll: true })
  }
  const refresh = async () => {
    if (busy) { queued = true; return }
    busy = true
    try {
      const res = await fetch(location.href, { cache: 'no-cache', credentials: 'omit' })
      if (res.status === 404) { location.reload(); return }
      if (!res.ok) throw new Error('Page unavailable')
      const next = new DOMParser().parseFromString(await res.text(), 'text/html')
      const main = next.querySelector('#mu-main')
      const meta = next.querySelector('meta[name="mu-status"]')
      const current = document.querySelector('#mu-main')
      if (current && main && meta) {
        replaceMain(current, main)
        document.querySelector('meta[name="mu-status"]')?.replaceWith(meta)
        document.title = next.title
      }
    } catch {
      startPolling()
    } finally {
      busy = false
      if (queued) { queued = false; schedule() }
    }
  }
  const startPolling = () => { polling ??= setInterval(refresh, 60000) }
  const schedule = () => {
    if (!timer) timer = setTimeout(() => { timer = undefined; refresh() }, Math.random() * 3000)
  }
  const stream = new EventSource(endpoint)
  stream.addEventListener('status', event => {
    let digest
    try { digest = JSON.parse(event.data).status_etag } catch { startPolling(); return }
    clearInterval(polling)
    polling = undefined
    if (digest !== document.querySelector('meta[name="mu-status"]')?.content) schedule()
  })
  stream.addEventListener('end', schedule)
  stream.onerror = startPolling
})()
