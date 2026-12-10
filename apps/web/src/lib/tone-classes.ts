import type { Tone } from '@/lib/format'

/** Badge colours shared by every Tone badge. */
export const TONE_CLASSES: Record<Tone, string> = {
  ok: 'bg-emerald-500/15 text-emerald-800 dark:text-emerald-400',
  warn: 'bg-amber-500/15 text-amber-900 dark:text-amber-400',
  down: 'bg-destructive/15 text-destructive dark:text-red-300',
  muted: 'bg-muted text-muted-foreground',
}
