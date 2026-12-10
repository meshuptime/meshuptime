import { describe, expect, it } from 'vitest'
// Raw text through Vite, not node:fs: a Node types reference here would leak Node's globals into the browser app's
// type-check (tsconfig.app.json includes src with only vite/client types).
import spec from '../../../../../openapi/openapi.json?raw'
import { isHostname, LIMITS, RESERVED_SLUGS } from './limits'

// The client mirrors in limits.ts are early feedback only; this fails the build when they drift from the API's schema.
// eslint-disable-next-line @typescript-eslint/no-explicit-any
const schemas = JSON.parse(spec).components.schemas as Record<string, any>
const write = schemas.StatusPageWrite.properties
const section = schemas.StatusPageSectionWrite.properties
const comp = schemas.StatusPageComponentWrite.properties

describe('limits mirror the OpenAPI schema', () => {
  it('slug pattern and reserved slugs', () => {
    expect(LIMITS.slug.source, 'LIMITS.slug drifted from StatusPageWrite.slug.pattern').toBe(write.slug.pattern)
    expect([...RESERVED_SLUGS].sort(), 'RESERVED_SLUGS drifted from x-reserved-slugs').toEqual(
      [...write.slug['x-reserved-slugs']].sort(),
    )
  })

  it.each([
    ['titleMax', () => write.title.maxLength],
    ['descriptionMax', () => write.description.maxLength],
    ['homeUrlMax', () => write.home_url.maxLength],
    ['uptimeMax', () => write.uptime_days.maximum],
    ['domainsMax', () => write.domains.maxItems],
    ['domainMax', () => write.domains.items.maxLength],
    ['sectionsMax', () => write.sections.maxItems],
    ['nameMax', () => section.name.maxLength],
    ['nameMax', () => comp.name.maxLength],
    ['componentsMax', () => section.components.maxItems],
  ] as const)('LIMITS.%s equals the schema', (key, get) => {
    expect(LIMITS[key], `LIMITS.${key} drifted from the schema`).toBe(get())
  })

  it('every hostname the OpenAPI pattern accepts passes isHostname (a mirror never blocks what the server accepts)', () => {
    const pattern = new RegExp(write.domains.items.pattern)
    const samples = [
      'example.com',
      'a.b',
      'status.acme.example.com',
      'Status.Acme.Example.COM',
      'example.com.',
      'xn--bcher-kva.example',
      'a-b.example.com',
      'a1.b2.c3',
      '1.example.com',
      'x'.repeat(63) + '.com',
      'my-site.co.uk',
    ]
    for (const h of samples) {
      expect(pattern.test(h), `sample ${h} should match the OpenAPI pattern`).toBe(true)
      expect(isHostname(h), `isHostname blocks ${h}, which the server accepts`).toBe(true)
    }
  })

  it('refuses what the pattern or the documented rules refuse', () => {
    for (const h of ['localhost', 'a.localhost', 'single', '1.2.3.4', '-a.example.com', 'a-.example.com', 'a b.example.com', 'bücher.example']) {
      expect(isHostname(h), h).toBe(false)
    }
  })
})
