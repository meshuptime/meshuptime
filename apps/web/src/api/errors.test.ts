import { describe, expect, it } from 'vitest'
import { toApiError } from './errors'

const res = (status = 409) => new Response(null, { status })

describe('toApiError hardening', () => {
  it('keeps well-formed conflicts and errors', () => {
    const e = toApiError(res(), {
      code: 'domain-taken',
      title: 't',
      conflicts: [{ path: 'domains.1', value: 'b.example.com' }],
      errors: [{ path: 'slug', message: 'bad' }],
    })
    expect(e.conflicts).toEqual([{ path: 'domains.1', value: 'b.example.com' }])
    expect(e.fieldErrors).toEqual([{ field: 'slug', message: 'bad' }])
  })

  it('drops malformed conflicts and errors without throwing', () => {
    const e = toApiError(res(), {
      code: 'slug-taken',
      title: 't',
      conflicts: [null, 7, 'x', { path: 1, value: 'v' }, { path: 'slug' }, { path: 'slug', value: 'ok' }],
      errors: [null, 'x', { path: 'a' }, { message: 'm' }, { path: 'b', message: 'ok' }],
    })
    expect(e.conflicts).toEqual([{ path: 'slug', value: 'ok' }])
    expect(e.fieldErrors).toEqual([{ field: 'b', message: 'ok' }])
  })

  it('keeps only string title, detail and ids from an untrusted body', () => {
    const e = toApiError(res(), { code: 'domain-taken', title: 5, detail: { a: 1 }, request_id: 9, resource_id: [] })
    expect(e.title).toBe(res().statusText)
    expect(e.detail).toBeUndefined()
    expect(e.requestId).toBeUndefined()
    expect(e.resourceId).toBeUndefined()
  })

  it.each([['str'], [{}], [42], [null]])('ignores non-array conflicts/errors %j', (bad) => {
    const e = toApiError(res(), { code: 'slug-taken', title: 't', conflicts: bad, errors: bad })
    expect(e.conflicts).toEqual([])
    expect(e.fieldErrors).toEqual([])
  })
})
