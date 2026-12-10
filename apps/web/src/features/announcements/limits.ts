/**
 * Early feedback only: these mirror the limits in the API's schema (`AnnouncementWrite`) so the form can say so before a
 * round trip; `contract.test.ts` fails when they drift. The server stays the authority and every 422 it sends is shown.
 */
export const LIMITS = {
  titleMax: 120,
  bodyMax: 2000,
  pagesMax: 20,
  /** `ends_at` is at most this many days after `starts_at`. */
  maxWindowDays: 366,
} as const
