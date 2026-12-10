import { http, HttpResponse } from 'msw'
import { server } from './msw'

export const sessionBody = (permissions: string[]) => ({
  principal: { kind: 'user', user: { id: 'u1', display_name: 'ada', role: 'admin', status: 'active', created_at: '2026-01-01T00:00:00Z' } },
  via: 'session',
  permissions,
  csrf_token: 'c1',
})

export const WRITE = ['monitors:read', 'monitors:write']
export const READ = ['monitors:read']
export const ID = '00000000-0000-0000-0000-000000000001'
export const rev = (n: number, extra: object = {}) => ({
  id: `00000000-0000-0000-0000-00000000010${n}`,
  clock: 1000 + n,
  kind: n === 1 ? 'create' : 'update',
  created_at: '2026-12-06T09:00:00Z',
  author_node_id: `00000000-0000-0000-0000-00000000020${n}`,
  ...extra,
})

export const spec = (name: string) => ({
  name,
  check: { type: 'tcp', host: 'example.com', port: 22 },
  interval_seconds: 60,
  timeout_ms: 5000,
  enabled: true,
  policy: { mode: 'all_eligible' },
})

export const monitor = (over: object = {}) => ({
  id: ID,
  status: 'active',
  read_only: false,
  revision: rev(1),
  conflicts: [],
  created_at: '2026-12-06T08:00:00Z',
  ...spec('web'),
  ...over,
})

export function mockSession(permissions: string[]) {
  server.use(http.get('/api/v1/auth/session', () => HttpResponse.json(sessionBody(permissions))))
}

export const problem = (status: number, code: string, title: string, extra: object = {}) =>
  HttpResponse.json({ type: 'about:blank', title, status, code, ...extra }, { status, headers: { 'content-type': 'application/problem+json' } })

export const NODE_A = '00000000-0000-0000-0000-0000000000a1'
export const NODE_B = '00000000-0000-0000-0000-0000000000b2'
export const NODE_C = '00000000-0000-0000-0000-0000000000c3'
export const node = (id: string, name: string, region = 'eu') => ({ node_id: id, name, region })

/** A `/schedule` body: ranks A, B, C, last run on B, next windows C, A, B, C. */
export const schedule = (over: object = {}) => ({
  monitor_id: ID,
  mode: 'round_robin',
  assigned: [],
  rank: [node(NODE_A, 'alpha'), node(NODE_B, 'bravo', 'us'), node(NODE_C, 'charlie')],
  settled: true,
  windows: [NODE_C, NODE_A, NODE_B, NODE_C].map((owner, i) => ({
    start: `2026-12-06T10:0${i}:00Z`,
    owner,
  })),
  last_run: { node_id: NODE_B, window_start: '2026-12-06T09:59:00Z', verdict: 'up', observed_at: '2026-12-06T09:59:02Z' },
  ...over,
})
