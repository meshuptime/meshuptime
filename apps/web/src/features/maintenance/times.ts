const LOCAL_INPUT = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})$/
const DAY_MS = 86_400_000

export const MAX_WINDOW_MS = 30 * DAY_MS
export const MAX_START_AHEAD_MS = 365 * DAY_MS

const pad = (n: number, width = 2) => String(n).padStart(width, '0')

/** An RFC 3339 UTC instant without fractional seconds, as the API takes it. */
const toInstant = (d: Date) => d.toISOString().replace(/\.\d{3}Z$/, 'Z')

/** A `datetime-local` value (`YYYY-MM-DDTHH:mm`) for a Date, read in the browser's zone. */
function toLocalInput(d: Date): string {
  return `${pad(d.getFullYear(), 4)}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`
}

/**
 * Reads a `datetime-local` value as the browser's local time and returns the UTC instant.
 * `null` for a malformed value or a local time that does not exist (the hour skipped when clocks go forward).
 * A local time that happens twice (clocks going back) resolves to its first occurrence.
 */
export function localToInstant(local: string): string | null {
  if (!LOCAL_INPUT.test(local)) return null
  const d = new Date(local) // a date-time without an offset is read in the local zone
  if (Number.isNaN(d.getTime())) return null
  // A skipped time is shifted forward by Date; reading it back exposes that (and impossible dates like Feb 30).
  return toLocalInput(d) === local ? toInstant(d) : null
}

/** The `datetime-local` value showing an instant in the browser's local time; `''` if it is not a date. */
export function instantToLocal(iso: string): string {
  const d = new Date(iso)
  return Number.isNaN(d.getTime()) ? '' : toLocalInput(d)
}

/**
 * The instant to send for a `datetime-local` value. The input holds minutes, so an instant the API holds with seconds or
 * fractions (an end the server set to its own now) would be rewritten by a round trip through it. While the input still
 * shows the original's local value the field is untouched: send the original instant unchanged.
 */
export function instantToSend(local: string, original: string | null | undefined): string | null {
  if (original && instantToLocal(original) === local) return original
  return localToInstant(local)
}

export interface WindowProblems {
  starts?: string
  ends?: string
}

/**
 * The API's rules for a window: the end after the start, at most 30 days later and in the future; the start within
 * a year from now. A start that has passed is fine (an in-progress window keeps its start).
 */
export function windowProblems({ startsAt, endsAt, now }: { startsAt: string; endsAt: string; now: number }): WindowProblems {
  const start = Date.parse(startsAt)
  const end = Date.parse(endsAt)
  const out: WindowProblems = {}
  if (start > now + MAX_START_AHEAD_MS) out.starts = 'The start must be within a year from now'
  if (end <= start) out.ends = 'The end must be after the start'
  else if (end - start > MAX_WINDOW_MS) out.ends = 'A window lasts at most 30 days'
  else if (end <= now) out.ends = 'The end must be in the future'
  return out
}
