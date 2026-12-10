import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest'
import { instantToLocal, localToInstant, windowProblems } from './times'

// The conversions go through the runtime's time zone, so these tests pin one with DST. Node re-reads
// process.env.TZ when it is assigned (vi.stubEnv does that), which changes the zone for the whole worker (each
// test file has its own); it is restored afterwards. The guard below fails loudly if the runtime ever ignores it.
beforeAll(() => {
  vi.stubEnv('TZ', 'America/Chicago')
  // Guard: if the runtime ignored TZ, the DST assertions below would be meaningless.
  expect(new Date(2026, 0, 15).getTimezoneOffset()).toBe(360)
  expect(new Date(2026, 6, 15).getTimezoneOffset()).toBe(300)
})
afterAll(() => {
  vi.unstubAllEnvs()
})

describe('local to UTC', () => {
  it('converts local 09:00 with the offset in force on that date', () => {
    expect(localToInstant('2026-01-15T09:00')).toBe('2026-01-15T15:00:00Z') // CST, UTC-6
    expect(localToInstant('2026-07-15T09:00')).toBe('2026-07-15T14:00:00Z') // CDT, UTC-5
  })

  it('keeps 09:00 local on both sides of the spring-forward change (2026-03-08)', () => {
    const before = localToInstant('2026-03-07T09:00')!
    const after = localToInstant('2026-03-09T09:00')!
    expect(before).toBe('2026-03-07T15:00:00Z')
    expect(after).toBe('2026-03-09T14:00:00Z')
    // 09:00 to 09:00 across the change is 47 real hours, not 48.
    expect((Date.parse(after) - Date.parse(before)) / 3_600_000).toBe(47)
    expect(instantToLocal(before)).toBe('2026-03-07T09:00')
    expect(instantToLocal(after)).toBe('2026-03-09T09:00')
  })

  it('keeps 09:00 local on both sides of the fall-back change (2026-11-01)', () => {
    const before = localToInstant('2026-10-31T09:00')!
    const after = localToInstant('2026-11-02T09:00')!
    expect(before).toBe('2026-10-31T14:00:00Z')
    expect(after).toBe('2026-11-02T15:00:00Z')
    expect((Date.parse(after) - Date.parse(before)) / 3_600_000).toBe(49)
    expect(instantToLocal(after)).toBe('2026-11-02T09:00')
  })

  it('rejects a local time that does not exist (the skipped hour)', () => {
    expect(localToInstant('2026-03-08T02:30')).toBeNull()
    expect(localToInstant('2026-03-08T03:30')).toBe('2026-03-08T08:30:00Z')
  })

  it('takes the first occurrence of a repeated local time', () => {
    expect(localToInstant('2026-11-01T01:30')).toBe('2026-11-01T06:30:00Z') // CDT, before the clocks go back
  })

  it('rejects malformed input', () => {
    expect(localToInstant('')).toBeNull()
    expect(localToInstant('tomorrow')).toBeNull()
    expect(localToInstant('2026-13-01T09:00')).toBeNull()
  })

  it('reads an instant back as local time', () => {
    expect(instantToLocal('2026-12-07T01:00:00Z')).toBe('2026-12-06T19:00')
    expect(instantToLocal('2026-03-08T08:30:00Z')).toBe('2026-03-08T03:30')
    expect(instantToLocal('not a date')).toBe('')
  })
})

describe('window validation', () => {
  const now = Date.parse('2026-12-06T12:00:00Z')
  const check = (startsAt: string, endsAt: string) => windowProblems({ startsAt, endsAt, now })

  it('accepts a window that ends after it starts, in the future', () => {
    expect(check('2026-12-07T01:00:00Z', '2026-12-07T02:00:00Z')).toEqual({})
  })

  it('needs the end after the start', () => {
    expect(check('2026-12-07T02:00:00Z', '2026-12-07T02:00:00Z').ends).toMatch(/after the start/i)
    expect(check('2026-12-07T02:00:00Z', '2026-12-07T01:00:00Z').ends).toMatch(/after the start/i)
  })

  it('allows exactly 30 days, not a second more', () => {
    expect(check('2026-12-07T00:00:00Z', '2027-01-06T00:00:00Z')).toEqual({})
    expect(check('2026-12-07T00:00:00Z', '2027-01-06T00:00:01Z').ends).toMatch(/30 days/i)
  })

  it('needs the end in the future', () => {
    expect(check('2026-12-06T10:00:00Z', '2026-12-06T11:00:00Z').ends).toMatch(/future/i)
  })

  it('allows a start that has passed while the end is still ahead (an in-progress window)', () => {
    expect(check('2026-12-06T10:00:00Z', '2026-12-06T13:00:00Z')).toEqual({})
  })

  it('needs the start within a year', () => {
    expect(check('2027-12-07T00:00:00Z', '2027-12-07T01:00:00Z').starts).toMatch(/year/i)
  })
})
