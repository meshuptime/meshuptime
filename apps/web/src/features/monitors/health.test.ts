import { describe, expect, it } from 'vitest'
import { healthTone, reasonLabel } from './health'

describe('healthTone', () => {
  it.each([
    ['operational', 'ok'],
    ['degraded', 'warn'],
    ['down', 'down'],
    ['unknown', 'muted'],
    ['maintenance', 'muted'],
    ['paused', 'muted'],
    ['something_new', 'muted'],
  ])('%s -> %s', (state, tone) => {
    expect(healthTone(state)).toBe(tone)
  })
})

describe('reasonLabel', () => {
  it('replaces underscores with spaces', () => {
    expect(reasonLabel('awaiting_first_ping')).toBe('awaiting first ping')
    expect(reasonLabel('stale')).toBe('stale')
  })
})
