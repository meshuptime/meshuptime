import { queryOptions } from '@tanstack/react-query'
import { api, unwrap } from '@/api/client'

/** Public `GET /api/v1/auth/config`: passkey availability and whether first-run setup is open. */
export const authConfigQuery = queryOptions({
  queryKey: ['auth-config'],
  queryFn: () => unwrap(api.GET('/api/v1/auth/config')),
})
