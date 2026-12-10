/**
 * `?redirect=` is attacker-controllable, so only same-origin relative paths are followed.
 * Anything else (absolute URLs, `//host`, `/\host`, other schemes) falls back to `/`.
 */
export function safeRedirect(value: unknown): string {
  if (typeof value !== 'string' || !value.startsWith('/')) return '/'
  if (value.startsWith('//') || value.startsWith('/\\')) return '/'
  try {
    const url = new URL(value, location.origin)
    if (url.origin !== location.origin) return '/'
    // Normalisation can turn `/..//host` into `//host`, which browsers read as protocol-relative.
    if (url.pathname.startsWith('//') || url.pathname.startsWith('/\\')) return '/'
    return url.pathname + url.search + url.hash
  } catch {
    return '/'
  }
}
