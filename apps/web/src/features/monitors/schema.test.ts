import { describe, expect, it } from 'vitest'
import { monitorWriteSchema, defaultCheck, defaultPolicy, emptyMonitor, fromResponse, toWriteBody, CHECK_TYPES, DEFAULT_HEALTH, healthFormValues, type MonitorResponse, type MonitorWrite } from './schema'

const base = { name: 'm', interval_seconds: 60, timeout_ms: 5000, enabled: true }
const valid = {
  http: { type: 'http', url: 'https://example.com' },
  tcp: { type: 'tcp', host: 'example.com', port: 22 },
  dns: { type: 'dns', name: 'example.com', record_type: 'a' },
  tls: { type: 'tls', host: 'example.com', port: 443, min_days_remaining: 14 },
  heartbeat: { type: 'heartbeat', grace_seconds: 60 },
}

describe('monitorWriteSchema', () => {
  it('accepts a minimal valid monitor for each of the 5 check types', () => {
    for (const type of CHECK_TYPES) {
      const r = monitorWriteSchema.safeParse({ ...base, check: valid[type] })
      expect(r.success, type).toBe(true)
    }
  })

  it('rejects interval_seconds 9 and 86401', () => {
    for (const interval_seconds of [9, 86401]) {
      const r = monitorWriteSchema.safeParse({ ...base, interval_seconds, timeout_ms: 100, check: valid.tcp })
      expect(r.success).toBe(false)
    }
  })

  it('rejects a 201-char name', () => {
    expect(monitorWriteSchema.safeParse({ ...base, name: 'x'.repeat(201), check: valid.tcp }).success).toBe(false)
    expect(monitorWriteSchema.safeParse({ ...base, name: 'x'.repeat(200), check: valid.tcp }).success).toBe(true)
  })

  it('rejects timeout above interval and the http list bounds', () => {
    expect(monitorWriteSchema.safeParse({ ...base, interval_seconds: 10, timeout_ms: 10001, check: valid.tcp }).success).toBe(false)
    const http = (c: object) => monitorWriteSchema.safeParse({ ...base, check: { ...valid.http, ...c } }).success
    expect(http({ expected_status: Array(21).fill(200) })).toBe(false)
    expect(http({ body_contains: 'é'.repeat(513) })).toBe(false) // 1026 bytes
    expect(http({ body_contains: 'é'.repeat(512) })).toBe(true)
    expect(http({ headers: Object.fromEntries(Array.from({ length: 21 }, (_, i) => [`h${i}`, 'v'])) })).toBe(false)
  })

  it('defaultCheck builds a value for every type', () => {
    for (const t of CHECK_TYPES) expect(defaultCheck(t).type).toBe(t)
  })

  it('enforces the server bounds', () => {
    const ok = (o: object) => monitorWriteSchema.safeParse({ ...base, check: valid.tcp, ...o }).success
    const http = (c: object) => monitorWriteSchema.safeParse({ ...base, check: { ...valid.http, ...c } }).success
    const dns = (c: object) => monitorWriteSchema.safeParse({ ...base, check: { ...valid.dns, ...c } }).success
    expect(ok({ policy: { mode: 'regions', regions: ['eu'], per_region: 0 } })).toBe(false)
    expect(ok({ policy: { mode: 'regions', regions: ['eu'], per_region: 101 } })).toBe(false)
    expect(ok({ policy: { mode: 'regions', regions: ['eu'], per_region: 100 } })).toBe(true)
    expect(ok({ policy: { mode: 'regions', regions: Array(21).fill('eu'), per_region: 1 } })).toBe(false)
    expect(ok({ policy: { mode: 'regions', regions: ['x'.repeat(65)], per_region: 1 } })).toBe(false)
    expect(ok({ policy: { mode: 'regions', regions: [''], per_region: 1 } })).toBe(false)
    expect(ok({ policy: { mode: 'replicated', replicas: 0 } })).toBe(false)
    expect(ok({ policy: { mode: 'replicated', replicas: 1001 } })).toBe(false)
    expect(ok({ policy: { mode: 'replicated', replicas: 1000 } })).toBe(true)
    expect(http({ expected_status: [99] })).toBe(false)
    expect(http({ expected_status: [600] })).toBe(false)
    expect(http({ expected_status: [100, 599] })).toBe(true)
    expect(dns({ expected: [''] })).toBe(false)
    expect(dns({ expected: ['x'.repeat(256)] })).toBe(false)
    expect(dns({ expected: ['x'.repeat(255)] })).toBe(true)
  })

  it('counts the name in code points and rejects C1 controls', () => {
    const name = (n: string) => monitorWriteSchema.safeParse({ ...base, name: n, check: valid.tcp }).success
    expect(name('😀'.repeat(200))).toBe(true) // 400 UTF-16 units, 200 characters
    expect(name('😀'.repeat(201))).toBe(false)
    expect(name('a\u0085b')).toBe(false)
    expect(name('a\u009fb')).toBe(false)
    expect(name('a\u0000b')).toBe(false)
  })
})

describe('run-on defaults', () => {
  it('new monitors rotate, and every mode has a default', () => {
    expect(emptyMonitor().policy).toEqual({ mode: 'round_robin' })
    expect(defaultPolicy('single')).toEqual({ mode: 'single' })
    expect(defaultPolicy('all_eligible')).toEqual({ mode: 'all_eligible' })
  })

  it('accepts round_robin and single, with health carried through', () => {
    const health = { fail_after: 3, recover_after: 2, min_fresh: 1, freshness_seconds: 120, rule: 'majority' }
    for (const mode of ['round_robin', 'single']) {
      const r = monitorWriteSchema.safeParse({ ...base, check: valid.tcp, policy: { mode }, health })
      expect(r.success, mode).toBe(true)
      expect(r.data?.health).toEqual(health)
    }
  })

  it('rejects health values outside 1-10 for the streaks', () => {
    const h = { fail_after: 11, recover_after: 2, min_fresh: 1 }
    expect(monitorWriteSchema.safeParse({ ...base, check: valid.tcp, health: h }).success).toBe(false)
  })

  it('fromResponse keeps a stored policy and health, and reads a missing one as all_eligible', () => {
    const m = {
      id: 'x', status: 'active', read_only: false, conflicts: [], created_at: 't', revision: { id: 'r', clock: 1, kind: 'create', created_at: 't', author_node_id: 'n' },
      name: 'w', check: valid.tcp, interval_seconds: 60, timeout_ms: 5000, enabled: true,
    } as unknown as MonitorResponse
    expect(fromResponse({ ...m, policy: { mode: 'all_eligible' } })?.policy).toEqual({ mode: 'all_eligible' })
    expect(fromResponse({ ...m, policy: { mode: 'single' } })?.policy).toEqual({ mode: 'single' })
    expect(fromResponse(m)?.policy).toEqual({ mode: 'all_eligible' })
    const health = { fail_after: 4, recover_after: 3, min_fresh: 2, rule: 'all' as const }
    expect(fromResponse({ ...m, health })?.health).toEqual(health)
  })
})

describe('toWriteBody health backstop', () => {
  const body = (policy: object, health: object) =>
    ({ ...base, check: valid.tcp, policy, health }) as unknown as Parameters<typeof toWriteBody>[0]
  const h = { fail_after: 2, recover_after: 2, min_fresh: 1 }

  it('swaps the regions rule for majority and clears its regions under one-runner modes', () => {
    for (const mode of ['round_robin', 'single']) {
      const out = toWriteBody(body({ mode }, { ...h, rule: 'regions', regions: ['eu'] }))
      expect(out.health).toEqual({ ...h, rule: 'majority', regions: [] })
    }
  })

  it('caps min_fresh at 1 under one-runner modes only', () => {
    expect(toWriteBody(body({ mode: 'single' }, { ...h, min_fresh: 3, rule: 'all' })).health?.min_fresh).toBe(1)
    expect(toWriteBody(body({ mode: 'all_eligible' }, { ...h, min_fresh: 3, rule: 'all' })).health?.min_fresh).toBe(3)
  })

  it('keeps the regions rule and its regions where several nodes check', () => {
    const keep = toWriteBody(body({ mode: 'all_eligible' }, { ...h, rule: 'regions', regions: ['eu'] }))
    expect(keep.health).toEqual({ ...h, rule: 'regions', regions: ['eu'] })
  })

  it('omits all-default health on a new one-runner monitor, as on any other', () => {
    expect('health' in toWriteBody(body({ mode: 'round_robin' }, healthFormValues(undefined)), false)).toBe(false)
  })
})

describe('toWriteBody for heartbeat monitors', () => {
  const heartbeat = (policy?: object) =>
    ({ ...base, check: valid.heartbeat, ...(policy ? { policy } : {}) }) as unknown as Parameters<typeof toWriteBody>[0]

  it('sends every eligible node instead of a one-runner mode or none, which the server refuses', () => {
    for (const mode of ['round_robin', 'single']) {
      expect(toWriteBody(heartbeat({ mode })).policy).toEqual({ mode: 'all_eligible' })
    }
    expect(toWriteBody(heartbeat()).policy).toEqual({ mode: 'all_eligible' })
  })

  it('keeps a stored multi-runner policy', () => {
    expect(toWriteBody(heartbeat({ mode: 'replicated', replicas: 2 })).policy).toEqual({ mode: 'replicated', replicas: 2 })
  })
})

describe('health policy', () => {
  const parse = (health: object, extra: object = {}) =>
    monitorWriteSchema.safeParse({ ...base, check: valid.tcp, health: { ...DEFAULT_HEALTH, ...health }, ...extra })

  it('accepts the defaults and the bounds', () => {
    expect(parse({}).success).toBe(true)
    expect(parse({ fail_after: 1, recover_after: 10, min_fresh: 1000 }).success).toBe(true)
  })

  it('rejects out-of-range counts', () => {
    for (const h of [{ fail_after: 0 }, { fail_after: 11 }, { recover_after: 0 }, { recover_after: 11 }, { min_fresh: 0 }, { min_fresh: 1001 }, { fail_after: 1.5 }]) {
      expect(parse(h).success, JSON.stringify(h)).toBe(false)
    }
  })

  it('freshness lower bound is max(interval, 60) + interval', () => {
    // interval 60: min 120
    expect(parse({ freshness_seconds: 119 }).success).toBe(false)
    expect(parse({ freshness_seconds: 120 }).success).toBe(true)
    // interval 10: min 70 (the 60 s floor applies)
    expect(parse({ freshness_seconds: 69 }, { interval_seconds: 10, timeout_ms: 100 }).success).toBe(false)
    expect(parse({ freshness_seconds: 70 }, { interval_seconds: 10, timeout_ms: 100 }).success).toBe(true)
    // interval 300: min 600
    expect(parse({ freshness_seconds: 599 }, { interval_seconds: 300 }).success).toBe(false)
    expect(parse({ freshness_seconds: 600 }, { interval_seconds: 300 }).success).toBe(true)
  })

  it('freshness upper bound is 604800 and null/absent is allowed', () => {
    expect(parse({ freshness_seconds: 604800 }).success).toBe(true)
    expect(parse({ freshness_seconds: 604801 }).success).toBe(false)
    expect(parse({ freshness_seconds: null }).success).toBe(true)
  })

  it('regions are required for the regions rule and forbidden otherwise', () => {
    expect(parse({ rule: 'regions', regions: [] }).success).toBe(false)
    expect(parse({ rule: 'regions', regions: ['eu'] }).success).toBe(true)
    expect(parse({ rule: 'majority', regions: ['eu'] }).success).toBe(false)
    expect(parse({ rule: 'regions', regions: ['x'.repeat(65)] }).success).toBe(false)
    expect(parse({ rule: 'regions', regions: Array.from({ length: 21 }, (_, i) => `r${i}`) }).success).toBe(false)
  })

  it('health is optional', () => {
    expect(monitorWriteSchema.safeParse({ ...base, check: valid.tcp }).success).toBe(true)
  })

  it('heartbeat grace is 0 to 604800', () => {
    const hb = (grace_seconds: number) => monitorWriteSchema.safeParse({ ...base, check: { type: 'heartbeat', grace_seconds } }).success
    expect(hb(0)).toBe(true)
    expect(hb(604800)).toBe(true)
    expect(hb(-1)).toBe(false)
    expect(hb(604801)).toBe(false)
  })
})

describe('toWriteBody health omission', () => {
  const body = (health?: MonitorWrite['health']): MonitorWrite => ({
    name: 'm', check: { type: 'tcp', host: 'h', port: 1 }, interval_seconds: 60, timeout_ms: 5000, enabled: true, health,
  })
  it('omits an all-defaults policy when the monitor had none', () => {
    expect('health' in toWriteBody(body(healthFormValues(undefined) as never), false)).toBe(false)
  })
  it('keeps an all-defaults policy the monitor already had', () => {
    expect(toWriteBody(body(healthFormValues(undefined) as never), true).health).toMatchObject({ rule: 'majority', fail_after: 2 })
  })
  it('sends what the user changed, without a null freshness', () => {
    const h = toWriteBody(body({ ...healthFormValues(undefined), fail_after: 3 } as never), false).health!
    expect(h.fail_after).toBe(3)
    expect('freshness_seconds' in h).toBe(false)
    const f = toWriteBody(body({ ...healthFormValues(undefined), freshness_seconds: 300 } as never), false).health!
    expect(f.freshness_seconds).toBe(300)
  })
})
