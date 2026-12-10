import type { QueryClient } from '@tanstack/react-query'
import { expect } from 'vitest'

/** One-time secrets must live only in the show-once dialog, never in React Query's mutation cache. */
export function expectNoSecretInMutations(qc: QueryClient, secret: string) {
  for (const m of qc.getMutationCache().getAll()) {
    expect(JSON.stringify(m.state.data ?? null)).not.toContain(secret)
  }
}
