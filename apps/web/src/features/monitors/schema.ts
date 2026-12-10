import { z } from 'zod'
import type { components } from '@/api/schema'

export type MonitorWrite = components['schemas']['MonitorWrite']
export type MonitorResponse = components['schemas']['MonitorResponse']
export type RevisionRef = components['schemas']['RevisionRef']
export type RevisionResponse = components['schemas']['RevisionResponse']
export type CheckDto = components['schemas']['CheckDto']
export type PolicyDto = components['schemas']['PolicyDto']
export type HealthPolicyDto = components['schemas']['HealthPolicyDto']

export const CHECK_TYPES = ['http', 'tcp', 'dns', 'tls', 'heartbeat'] as const
export type CheckType = (typeof CHECK_TYPES)[number]
export const POLICY_MODES = ['round_robin', 'single', 'all_eligible', 'regions', 'replicated'] as const
export type PolicyMode = (typeof POLICY_MODES)[number]

/** Modes where one node runs each window: the multi-node health rules do not apply. */
export const isOneRunner = (mode: string | undefined) => mode === 'round_robin' || mode === 'single'

const utf8Bytes = (s: string) => new TextEncoder().encode(s).length
const chars = (s: string) => [...s].length // code points, as the server counts
const noControl = (s: string) =>
  ![...s].some((c) => {
    const n = c.codePointAt(0) ?? 0
    return n < 32 || (n >= 127 && n <= 159)
  })
const port = z.number().int().min(1).max(65535)
const host = z.string().min(1, 'Required').max(253)

const httpCheck = z.object({
  type: z.literal('http'),
  url: z
    .string()
    .min(1, 'Required')
    .max(2048)
    .refine((u) => /^https?:\/\/[^/@\s]+(?:[/?#].*)?$/i.test(u), 'Must be an http or https URL without credentials'),
  method: z.enum(['get', 'head', 'post']).optional(),
  expected_status: z.array(z.number().int().min(100, 'Status codes are 100–599').max(599, 'Status codes are 100–599')).max(20, 'At most 20 status codes').optional(),
  body_contains: z
    .string()
    .nullable()
    .optional()
    .refine((s) => s == null || utf8Bytes(s) <= 1024, 'At most 1024 bytes'),
  headers: z
    .record(z.string(), z.string())
    .refine((h) => Object.keys(h).length <= 20, 'At most 20 headers')
    .optional(),
  follow_redirects: z.boolean().default(true),
})
const tcpCheck = z.object({ type: z.literal('tcp'), host, port })
const dnsCheck = z.object({
  type: z.literal('dns'),
  name: z.string().min(1, 'Required').max(253),
  record_type: z.enum(['a', 'aaaa', 'cname', 'mx', 'txt', 'ns']),
  expected: z.array(z.string().min(1).max(255)).max(20, 'At most 20 values').optional(),
})
const tlsCheck = z.object({
  type: z.literal('tls'),
  host,
  port,
  min_days_remaining: z.number().int().min(0).max(3650),
})
const heartbeatCheck = z.object({
  type: z.literal('heartbeat'),
  grace_seconds: z.number().int().min(0).max(604800),
})

export const checkSchema = z.discriminatedUnion('type', [httpCheck, tcpCheck, dnsCheck, tlsCheck, heartbeatCheck])

export const policySchema = z.discriminatedUnion('mode', [
  z.object({ mode: z.literal('round_robin') }),
  z.object({ mode: z.literal('single') }),
  z.object({ mode: z.literal('all_eligible') }),
  z.object({
    mode: z.literal('regions'),
    regions: z
      .array(z.string().refine((r) => chars(r) >= 1 && chars(r) <= 64, 'Region names are 1–64 characters'))
      .min(1, 'Name at least one region')
      .max(20, 'At most 20 regions'),
    per_region: z.number().int().min(1, 'At least 1').max(100, 'At most 100'),
  }),
  z.object({ mode: z.literal('replicated'), replicas: z.number().int().min(1, 'At least 1').max(1000, 'At most 1000') }),
])

export const HEALTH_RULES = ['any', 'majority', 'all', 'regions'] as const
export type HealthRule = (typeof HEALTH_RULES)[number]
const healthRange = (lo: number, hi: number) =>
  z.number().int(`Whole number from ${lo} to ${hi}`).min(lo, `At least ${lo}`).max(hi, `At most ${hi}`)

export const healthSchema = z.object({
  rule: z.enum(HEALTH_RULES).optional(),
  regions: z
    .array(z.string().refine((r) => chars(r) >= 1 && chars(r) <= 64 && noControl(r), 'Region names are 1–64 printable characters'))
    .max(20, 'At most 20 regions')
    .optional(),
  fail_after: healthRange(1, 10),
  recover_after: healthRange(1, 10),
  min_fresh: healthRange(1, 1000),
  freshness_seconds: z.number().int('Whole seconds').max(604800, 'At most 604800 seconds (7 days)').nullable().optional(),
})

export const HEALTH_RULE_LABELS: Record<HealthRule, string> = {
  any: 'Down when any node sees it down',
  majority: 'Down when a majority of nodes see it down',
  all: 'Down when every node sees it down',
  regions: 'Down when every node in one of the regions sees it down',
}

/** The server's defaults, shown in the form and treated as "not customised". */
export const DEFAULT_HEALTH = {
  rule: 'majority',
  regions: [],
  fail_after: 2,
  recover_after: 2,
  min_fresh: 1,
  freshness_seconds: null,
} satisfies z.input<typeof healthSchema>

/** The smallest freshness window the server accepts for an interval. */
export const minFreshness = (intervalSeconds: number) => Math.max(intervalSeconds, 60) + intervalSeconds

export const monitorWriteSchema = z
  .object({
    name: z
      .string()
      .refine((n) => chars(n) >= 1, 'Required')
      .refine((n) => chars(n) <= 200, 'At most 200 characters')
      .refine(noControl, 'No control characters'),
    check: checkSchema,
    interval_seconds: z.number().int().min(10, 'At least 10 seconds').max(86400, 'At most 86400 seconds'),
    timeout_ms: z.number().int().min(100, 'At least 100 ms').max(60000, 'At most 60000 ms'),
    enabled: z.boolean(),
    policy: policySchema.optional(),
    health: healthSchema.optional(),
  })
  .superRefine((m, ctx) => {
    const h = m.health
    if (h) {
      const regions = h.regions ?? []
      if (h.rule === 'regions' && regions.length < 1) {
        ctx.addIssue({ code: 'custom', path: ['health', 'regions'], message: 'Name at least one region' })
      }
      if (h.rule !== 'regions' && regions.length > 0) {
        ctx.addIssue({ code: 'custom', path: ['health', 'regions'], message: 'Only the regions rule takes regions' })
      }
      if (h.freshness_seconds != null && Number.isFinite(m.interval_seconds)) {
        const min = minFreshness(m.interval_seconds)
        if (h.freshness_seconds < min) {
          ctx.addIssue({
            code: 'custom',
            path: ['health', 'freshness_seconds'],
            message: `At least ${min} seconds (the larger of 60 and the interval, plus the interval)`,
          })
        }
      }
    }
    if (Number.isFinite(m.interval_seconds) && m.timeout_ms > m.interval_seconds * 1000) {
      ctx.addIssue({
        code: 'custom',
        path: ['timeout_ms'],
        message: 'At most interval_seconds × 1000',
      })
    }
  })

/** What the form edits: `follow_redirects` may still be unset before parsing. */
export type MonitorFormValues = z.input<typeof monitorWriteSchema>

// Compile-time proof that a parsed value is a valid API body.
type Parsed = z.infer<typeof monitorWriteSchema>
export const _assignable = (v: Parsed): MonitorWrite => v

export function defaultCheck(type: CheckType): CheckDto {
  switch (type) {
    case 'http':
      return { type, url: '', method: 'get', expected_status: [], body_contains: '', headers: {}, follow_redirects: true }
    case 'tcp':
      return { type, host: '', port: 443 }
    case 'dns':
      return { type, name: '', record_type: 'a', expected: [] }
    case 'tls':
      return { type, host: '', port: 443, min_days_remaining: 14 }
    case 'heartbeat':
      return { type, grace_seconds: 60 }
  }
}

export function defaultPolicy(mode: PolicyMode): PolicyDto {
  switch (mode) {
    case 'round_robin':
    case 'single':
    case 'all_eligible':
      return { mode }
    case 'regions':
      return { mode, regions: [], per_region: 1 }
    case 'replicated':
      return { mode, replicas: 1 }
  }
}

export function emptyMonitor(): MonitorWrite {
  return {
    name: '',
    check: defaultCheck('http'),
    interval_seconds: 60,
    timeout_ms: 10000,
    enabled: true,
    policy: defaultPolicy('round_robin'),
  }
}

export const isDefaultHealth = (h: HealthPolicyDto) =>
  (h.rule ?? 'majority') === DEFAULT_HEALTH.rule &&
  (h.regions ?? []).length === 0 &&
  h.fail_after === DEFAULT_HEALTH.fail_after &&
  h.recover_after === DEFAULT_HEALTH.recover_after &&
  h.min_fresh === DEFAULT_HEALTH.min_fresh &&
  h.freshness_seconds == null

/** The form's health values: the server defaults, overlaid with what the monitor has. */
export function healthFormValues(h: HealthPolicyDto | null | undefined): z.input<typeof healthSchema> {
  return {
    ...DEFAULT_HEALTH,
    ...(h ?? {}),
    rule: h?.rule ?? DEFAULT_HEALTH.rule,
    regions: h?.regions ?? [],
    freshness_seconds: h?.freshness_seconds ?? null,
  }
}

/**
 * Form values to API body: drops empty optional text and fills form-only defaults.
 * `hadHealth` says the monitor already carried a health policy: an all-defaults policy is then kept
 * as it is, otherwise it is omitted so the server applies its own defaults.
 */
export function toWriteBody(v: MonitorWrite, hadHealth = true): MonitorWrite {
  let out = v
  if (out.check.type === 'http' && !out.check.body_contains) {
    out = { ...out, check: { ...out.check, body_contains: null } }
  }
  // Heartbeat monitors are pinged, not checked: the server refuses the one-runner modes for them.
  if (out.check.type === 'heartbeat' && (!out.policy || isOneRunner(out.policy.mode))) {
    out = { ...out, policy: defaultPolicy('all_eligible') }
  }
  if (out.health) {
    let h = out.health
    // The server rejects the regions rule and min_fresh above 1 where one node runs each window.
    if (isOneRunner(out.policy?.mode)) {
      if (h.rule === 'regions') h = { ...h, rule: 'majority', regions: [] }
      if (h.min_fresh > 1) h = { ...h, min_fresh: 1 }
    }
    if (!hadHealth && isDefaultHealth(h)) {
      const { health: _omit, ...without } = out
      out = without
    } else if (h.freshness_seconds == null) {
      const { freshness_seconds: _null, ...rest } = h
      out = { ...out, health: rest }
    } else {
      out = { ...out, health: h }
    }
  }
  return out
}

/** A readable monitor's configuration, as an editable form value. */
export function fromResponse(m: MonitorResponse): MonitorWrite | null {
  if (m.name == null || !m.check || m.interval_seconds == null || m.timeout_ms == null) return null
  const defaults = m.check.type === 'http' ? { ...defaultCheck('http'), body_contains: null } : {}
  return {
    name: m.name,
    check: { ...defaults, ...m.check } as CheckDto,
    interval_seconds: m.interval_seconds,
    timeout_ms: m.timeout_ms,
    enabled: m.enabled ?? true,
    policy: m.policy ?? defaultPolicy('all_eligible'),
    // Stays unset when the monitor has none, so saving without edits sends what was stored.
    ...(m.health ? { health: m.health } : {}),
  }
}
