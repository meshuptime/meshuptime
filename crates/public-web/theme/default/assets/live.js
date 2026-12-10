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
      if (main && meta) {
        document.querySelector('#mu-main')?.replaceWith(main)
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
