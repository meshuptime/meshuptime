import type { Scope } from '@/auth/session'

// Single source of truth for the scope picker. Typed as a Record so adding or removing a ScopeDto
// value in the API schema is a compile error here until this list is updated.
const ALL: Record<Scope, true> = {
  'monitors:read': true,
  'monitors:write': true,
  'nodes:read': true,
  'mesh:read': true,
  'mesh:write': true,
  'system:read': true,
  'users:read': true,
  'users:write': true,
  'tokens:read': true,
  'tokens:write': true,
  'audit:read': true,
  'incidents:read': true,
  'incidents:write': true,
  'notifications:read': true,
  'notifications:write': true,
  'status_pages:read': true,
  'status_pages:write': true,
  'announcements:read': true,
  'announcements:write': true,
}

export const SCOPES = Object.keys(ALL) as Scope[]
