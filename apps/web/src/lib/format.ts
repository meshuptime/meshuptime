import type { components } from '@/api/schema'

export type Liveness = components['schemas']['LivenessDto']
export type Tone = 'ok' | 'warn' | 'down' | 'muted'

export function livenessTone(l: Liveness): Tone {
  switch (l) {
    case 'self':
    case 'alive':
      return 'ok'
    case 'suspect':
    case 'unknown':
      return 'warn'
    case 'down':
      return 'down'
    case 'left':
      return 'muted'
  }
}

const rtf = {
  long: new Intl.RelativeTimeFormat('en', { numeric: 'auto' }),
  narrow: new Intl.RelativeTimeFormat('en', { numeric: 'auto', style: 'narrow' }),
}
const UNITS: [Intl.RelativeTimeFormatUnit, number][] = [
  ['year', 31_536_000],
  ['month', 2_592_000],
  ['day', 86_400],
  ['hour', 3_600],
  ['minute', 60],
  ['second', 1],
]

/** "3 minutes ago" / "in 2 hours" for an ISO timestamp. */
export function formatRelative(iso: string, now: number = Date.now(), style: keyof typeof rtf = 'long'): string {
  const t = Date.parse(iso)
  if (Number.isNaN(t)) return iso
  const diff = Math.round((t - now) / 1000)
  const abs = Math.abs(diff)
  for (const [unit, secs] of UNITS) {
    if (abs >= secs || unit === 'second') return rtf[style].format(Math.trunc(diff / secs), unit)
  }
  return iso
}

/** 3700 -> "1h 1m", 59 -> "59s", 90000 -> "1d 1h". */
export function formatDuration(seconds: number): string {
  let s = Math.max(0, Math.floor(seconds))
  const d = Math.floor(s / 86_400)
  s -= d * 86_400
  const h = Math.floor(s / 3_600)
  s -= h * 3_600
  const m = Math.floor(s / 60)
  s -= m * 60
  if (d > 0) return h > 0 ? `${d}d ${h}h` : `${d}d`
  if (h > 0) return m > 0 ? `${h}h ${m}m` : `${h}h`
  if (m > 0) return s > 0 ? `${m}m ${s}s` : `${m}m`
  return `${s}s`
}

const lagNumber = new Intl.NumberFormat('en', { maximumFractionDigits: 2 })

/** Transport lag is fractional seconds. Keep tiny nonzero readings distinct from zero and missing samples. */
export function formatLag(seconds: number | null | undefined): string {
  if (seconds == null || !Number.isFinite(seconds)) return '—'
  if (seconds < 0) return `−${formatLag(-seconds)}`
  if (seconds > 0 && seconds < 0.00001) return '<0.01\u00a0ms'
  if (seconds < 1) return `${lagNumber.format(seconds * 1000)}\u00a0ms`
  if (seconds < 60) return `${lagNumber.format(seconds)}\u00a0s`
  return formatDuration(seconds).replace(' ', '\u00a0')
}

/** Probe latency is already an integer in milliseconds. */
export function formatLatency(ms: number | null | undefined): string {
  return ms == null ? '—' : `${ms}\u00a0ms`
}
