import { describe, expect, it } from 'vitest'
import { formatLag } from './format'

describe('replication lag', () => {
  it('distinguishes a missing sample, zero, and readings below display precision', () => {
    expect(formatLag(undefined)).toBe('—')
    expect(formatLag(null)).toBe('—')
    expect(formatLag(0)).toBe('0\u00a0ms')
    expect(formatLag(0.000001)).toBe('<0.01\u00a0ms')
  })

  it('keeps fractional readings compact and the unit on the same line', () => {
    expect(formatLag(0.012345678901234567)).toBe('12.35\u00a0ms')
    expect(formatLag(1)).toBe('1\u00a0s')
    expect(formatLag(1.23456789)).toBe('1.23\u00a0s')
    expect(formatLag(75.4)).toBe('1m\u00a015s')
  })
})
