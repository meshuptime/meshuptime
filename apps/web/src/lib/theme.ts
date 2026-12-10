import { useSyncExternalStore } from 'react'

export type Theme = 'dark' | 'light'

// A UI preference only, never a credential.
const KEY = 'mu-theme'

export function getTheme(): Theme {
  try {
    return localStorage.getItem(KEY) === 'light' ? 'light' : 'dark'
  } catch {
    return 'dark'
  }
}

const listeners = new Set<() => void>()
let current: Theme | null = null

function apply(t: Theme) {
  document.documentElement.classList.toggle('dark', t === 'dark')
  document.documentElement.style.colorScheme = t
  current = t
  for (const fn of [...listeners]) fn()
}

function subscribe(fn: () => void): () => void {
  listeners.add(fn)
  return () => {
    listeners.delete(fn)
  }
}

/** Reactive current theme; the top-bar toggle and the Toaster both follow it. */
export function useTheme(): Theme {
  return useSyncExternalStore(subscribe, () => current ?? getTheme(), () => 'dark')
}

/** Apply the stored theme (dark by default) to <html>. */
export function applyStoredTheme(): void {
  apply(getTheme())
}

export function setTheme(t: Theme): void {
  try {
    localStorage.setItem(KEY, t)
  } catch {
    // Storage unavailable (private mode): the choice lasts for this page only.
  }
  apply(t)
}
