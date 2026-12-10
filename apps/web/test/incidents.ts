import { http, HttpResponse } from 'msw'
import { sessionBody } from './monitors'
import { server } from './msw'

export const INC = '00000000-0000-0000-0000-0000000000c1'
export const M1 = '00000000-0000-0000-0000-0000000000a1'
export const M2 = '00000000-0000-0000-0000-0000000000a2'
export const NODE = '00000000-0000-0000-0000-0000000000d1'

export const IREAD = ['incidents:read', 'monitors:read']
export const IWRITE = ['incidents:read', 'incidents:write', 'monitors:read']

export const incident = (over: object = {}) => ({
  id: INC,
  kind: 'manual',
  lifecycle: 'open',
  title: 'Checkout is slow',
  impact: 'major',
  progress: 'investigating',
  monitors: [M1],
  opened_at: '2026-12-07T08:00:00Z',
  ...over,
})

let seq = 0
export const event = (kind: string, over: object = {}) => ({
  id: `00000000-0000-0000-0000-${String(++seq).padStart(12, '0')}`,
  at: '2026-12-07T08:00:00Z',
  author_node_id: NODE,
  author_principal: 'ada',
  kind,
  ...over,
})

export const detail = (over: object = {}, events: object[] = []) => ({ ...incident(over), events })

export function mockIncidentSession(permissions: string[]) {
  server.use(http.get('/api/v1/auth/session', () => HttpResponse.json(sessionBody(permissions))))
}

export function mockMonitorNames() {
  const rev = { id: 'r1', clock: 1, kind: 'create', created_at: '2026-12-06T09:00:00Z', author_node_id: NODE }
  server.use(
    http.get('/api/v1/monitors', () =>
      HttpResponse.json({
        items: [
          { id: M1, name: 'checkout-api', status: 'active', read_only: false, conflicts: [], revision: rev },
          { id: M2, name: 'search-api', status: 'active', read_only: false, conflicts: [], revision: rev },
        ],
      }),
    ),
  )
}
