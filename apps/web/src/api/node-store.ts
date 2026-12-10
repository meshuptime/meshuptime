type Listener = () => void

const listeners = new Set<Listener>()
let current: string | null = null

/** Last `X-Meshuptime-Node` seen on any response. */
export const nodeStore: {
  readonly lastNodeId: string | null
  set(id: string): void
  subscribe(fn: Listener): () => void
} = {
  get lastNodeId() {
    return current
  },
  set(id) {
    if (id === current) return
    current = id
    for (const fn of [...listeners]) fn()
  },
  subscribe(fn) {
    listeners.add(fn)
    return () => {
      listeners.delete(fn)
    }
  },
}
