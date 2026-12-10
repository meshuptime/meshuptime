/**
 * The enrollment token arrives in `#token=…`. Clearing the hash makes TanStack's history
 * re-run the route's `beforeLoad` without it, so the first read is kept here (memory only,
 * never storage) until enrollment succeeds.
 */
let captured: string | null = null

export function takeEnrollmentToken(routerHash: string): string | null {
  const hash = window.location.hash || routerHash
  if (hash) {
    const token = new URLSearchParams(hash.replace(/^#/, '')).get('token')
    if (token) captured = token
    // Keep history.state: TanStack stores its key and index there.
    window.history.replaceState(window.history.state, '', window.location.pathname + window.location.search)
  }
  return captured
}

export function clearEnrollmentToken(): void {
  captured = null
}
