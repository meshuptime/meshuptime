import { hasControl } from '@/lib/validation'

/**
 * Early feedback only: these mirror the limits in the API's schema (`StatusPageWrite`) so the form can say so before a
 * round trip. The server stays the authority and every 422 it sends is shown.
 */
export const LIMITS = {
  slug: /^[a-z0-9][a-z0-9-]{1,62}$/,
  titleMax: 100,
  descriptionMax: 500,
  homeUrlMax: 300,
  uptimeMax: 90,
  domainsMax: 5,
  sectionsMax: 20,
  nameMax: 60,
  componentsMax: 50,
  domainMax: 253,
} as const

/** `x-reserved-slugs`. */
export const RESERVED_SLUGS = ['api', 'admin', 'assets', 'docs', 'events', 'feeds', 'static', 'well-known']

/** Line breaks are the only control characters a description may hold. */
export const hasControlBesidesNewline = (t: string): boolean => hasControl(t.replaceAll('\n', ''))

/** Why a home URL is refused, or null: absolute http(s) with a host, no credentials, no fragment. */
export function homeUrlProblem(v: string): string | null {
  if ([...v].length > LIMITS.homeUrlMax) return `At most ${LIMITS.homeUrlMax} characters`
  let url: URL
  try {
    url = new URL(v)
  } catch {
    return 'Enter a full URL, for example https://example.com'
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') return 'The URL must start with http:// or https://'
  if (!url.hostname) return 'The URL needs a host'
  if (url.username || url.password) return 'The URL must not contain a username or password'
  if (url.hash || v.includes('#')) return 'The URL must not contain a fragment'
  return null
}

/** The server lowercases and drops one trailing dot before it validates a hostname. */
export const normalizeHost = (h: string): string => {
  const t = h.trim().toLowerCase()
  return t.endsWith('.') ? t.slice(0, -1) : t
}

const LABEL = /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/

/** ASCII LDH labels of 1-63 characters, at least two of them, a last label that is not all digits, not localhost. */
export function isHostname(input: string): boolean {
  const h = normalizeHost(input)
  if (h.length === 0 || h.length > LIMITS.domainMax) return false
  if (h === 'localhost' || h.endsWith('.localhost')) return false
  const labels = h.split('.')
  if (labels.length < 2) return false
  if (!labels.every((l) => LABEL.test(l))) return false
  return !/^[0-9]+$/.test(labels[labels.length - 1])
}
