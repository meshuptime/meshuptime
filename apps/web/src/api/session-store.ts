/** In-memory only. The CSRF token must never touch localStorage/sessionStorage. */
export const sessionStore: {
  csrfToken: string | null
  set(token: string | null): void
} = {
  csrfToken: null,
  set(token) {
    this.csrfToken = token
  },
}
