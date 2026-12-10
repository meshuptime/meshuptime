/**
 * One block of a `text/event-stream`. A block with data is an event (`data`, plus `event` and `id` if it had them); a
 * block without data dispatches nothing (WHATWG) but its `id` still moves the resume point, so it comes back as `{ id }`.
 */
export interface SseMessage {
  event?: string
  data?: string
  id?: string
}

const LINE_END = /\r\n|\r|\n/

/**
 * An incremental Server-Sent Events parser (the WHATWG event-stream format): feed it decoded text in any chunking and
 * it returns the blocks that completed. Comments (the server's keep-alive) and `retry` are dropped; the caller keeps
 * its own backoff.
 */
export class SseParser {
  #buffer = ''
  #block: SseMessage = {}
  #data: string[] = []
  #skipLf = false

  push(chunk: string): SseMessage[] {
    if (chunk === '') return []
    // The previous chunk ended in a CR that was taken as a line end: an LF opening this one is its other half.
    if (this.#skipLf && chunk.startsWith('\n')) chunk = chunk.slice(1)
    this.#skipLf = false
    this.#buffer += chunk
    const out: SseMessage[] = []
    for (;;) {
      const m = LINE_END.exec(this.#buffer)
      if (!m) break
      if (m[0] === '\r' && m.index === this.#buffer.length - 1) this.#skipLf = true
      const line = this.#buffer.slice(0, m.index)
      this.#buffer = this.#buffer.slice(m.index + m[0].length)
      this.#line(line, out)
    }
    return out
  }

  #line(line: string, out: SseMessage[]): void {
    if (line === '') {
      const block = this.#block
      if (this.#data.length > 0) out.push({ ...block, data: this.#data.join('\n') })
      else if (block.id !== undefined) out.push({ id: block.id })
      this.#block = {}
      this.#data = []
      return
    }
    if (line.startsWith(':')) return
    const colon = line.indexOf(':')
    const field = colon === -1 ? line : line.slice(0, colon)
    let value = colon === -1 ? '' : line.slice(colon + 1)
    if (value.startsWith(' ')) value = value.slice(1)
    switch (field) {
      case 'event':
        this.#block.event = value
        break
      case 'data':
        this.#data.push(value)
        break
      case 'id':
        if (!value.includes('\0')) this.#block.id = value
        break
      // `retry` and unknown fields are ignored.
    }
  }
}
