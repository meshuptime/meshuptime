import { ApiError } from '@/api/errors'

/** 412: the document changed on another node since the ETag we hold. */
export const isStale = (e: unknown): boolean =>
  e instanceof ApiError && (e.status === 412 || e.code === 'precondition-failed')

/** 409 `limit-reached`: the install is at the cap for this kind of document. */
export const isLimitReached = (e: unknown): e is ApiError =>
  e instanceof ApiError && e.status === 409 && e.code === 'limit-reached'
