import { describe, expect, it } from 'vitest'
// Raw text through Vite, as in the status-pages contract test (no Node globals in the browser app's type-check).
import spec from '../../../../../openapi/openapi.json?raw'
import { LIMITS } from './limits'
import { ORDERS, STATES } from './search'

// The mirrors in limits.ts are early feedback only; this fails the build when they drift from the API's schema.
// eslint-disable-next-line @typescript-eslint/no-explicit-any
const schemas = JSON.parse(spec).components.schemas as Record<string, any>
const write = schemas.AnnouncementWrite.properties

describe('announcement limits mirror the OpenAPI schema', () => {
  it.each([
    ['titleMax', () => write.title.maxLength],
    ['bodyMax', () => write.body.maxLength],
    ['pagesMax', () => write.pages.oneOf[1].maxItems],
  ] as const)('LIMITS.%s equals the schema', (key, get) => {
    expect(LIMITS[key], `LIMITS.${key} drifted from the schema`).toBe(get())
  })

  it('minimums are 1', () => {
    expect(write.title.minLength).toBe(1)
    expect(write.body.minLength).toBe(1)
    expect(write.pages.oneOf[1].minItems).toBe(1)
  })

  it('the window rule is documented as 366 days', () => {
    expect(write.ends_at.oneOf[0].description).toContain(`${LIMITS.maxWindowDays} days`)
  })

  it('the state and order enums are the ones the console offers', () => {
    expect([...STATES]).toEqual(schemas.AnnouncementStateDto.enum)
    expect([...ORDERS].sort()).toEqual([...schemas.AnnouncementOrderDto.enum].sort())
  })
})
