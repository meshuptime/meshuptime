/** The sign-up link for a user's enrollment token. The token lives only in the fragment, so it is never sent to a server. */
export function enrollmentLink(token: string): string {
  return `${location.origin}/enroll#token=${token}`
}
