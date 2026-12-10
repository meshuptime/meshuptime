import { describe, expect, it } from 'vitest'
import { safeRedirect } from './redirect'

describe('safeRedirect', () => {
  it.each([
    ['/monitors?x=1', '/monitors?x=1'],
    ['//evil.example', '/'],
    ['/\\evil.example', '/'],
    ['https://evil.example/', '/'],
    ['javascript:alert(1)', '/'],
    ['monitors', '/'],
    [undefined, '/'],
    ['', '/'],
    ['/..//evil.example', '/'],
    ['/.//evil.example', '/'],
    ['/%2e%2e//evil.example', '/'],
    ['/a\\..\\/evil.example', '/'],
  ])('%s -> %s', (input, out) => {
    expect(safeRedirect(input)).toBe(out)
  })
})
