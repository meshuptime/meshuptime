import '@testing-library/jest-dom/vitest'
import { cleanup } from '@testing-library/react'
import { afterAll, afterEach, beforeAll } from 'vitest'
import { server } from './msw'

// Node's Request (used by openapi-fetch under jsdom) rejects relative URLs, which browsers
// resolve against the page origin. Mirror the browser so the same-origin client works in tests.
const NativeRequest = globalThis.Request
globalThis.Request = class extends NativeRequest {
  constructor(input: RequestInfo | URL, init?: RequestInit) {
    super(
      typeof input === 'string' && input.startsWith('/') ? new URL(input, location.origin).href : input,
      init,
    )
  }
}

beforeAll(() => server.listen({ onUnhandledFrame: 'error' }))
afterEach(() => {
  cleanup() // vitest globals are off, so RTL's auto-cleanup is not registered
  server.resetHandlers()
})
afterAll(() => server.close())

// jsdom has no matchMedia (used by Sonner's system theme).
globalThis.matchMedia ??= ((query: string) => ({
  matches: false,
  media: query,
  onchange: null,
  addEventListener() {},
  removeEventListener() {},
  addListener() {},
  removeListener() {},
  dispatchEvent: () => false,
})) as typeof matchMedia

// jsdom has no ResizeObserver (Radix Checkbox inside a form measures its size).
globalThis.ResizeObserver ??= class {
  observe() {}
  unobserve() {}
  disconnect() {}
}
