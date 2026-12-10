import { describe, expect, it } from 'vitest'
import { SseParser } from './sse'

const parse = (...chunks: string[]) => {
  const p = new SseParser()
  return chunks.flatMap((c) => p.push(c))
}

describe('SseParser', () => {
  it('reads event, data and id; one leading space of a value is dropped', () => {
    expect(parse('id: b-1\nevent: monitor.health\ndata: {"a":1}\n\n')).toEqual([
      { id: 'b-1', event: 'monitor.health', data: '{"a":1}' },
    ])
    expect(parse('event:x\ndata:  two\n\n')).toEqual([{ event: 'x', data: ' two' }])
  })

  it('joins data lines with newlines', () => {
    expect(parse('data: a\ndata: b\n\n')).toEqual([{ data: 'a\nb' }])
  })

  it('ignores comments (the keep-alive), unknown fields and retry', () => {
    expect(parse(': keep-alive\n\n', 'retry: 5000\nfoo: bar\n\n')).toEqual([])
    expect(parse(': keep-alive\nevent: end\ndata: {}\n\n')).toEqual([{ event: 'end', data: '{}' }])
  })

  it('a block with only an id still reports it', () => {
    expect(parse('id: b-9\n\n')).toEqual([{ id: 'b-9' }])
  })

  it('a block with an event but no data line is not dispatched (WHATWG); its id still counts', () => {
    expect(parse('event: end\n\n')).toEqual([])
    expect(parse('id: b-9\nevent: x\n\n')).toEqual([{ id: 'b-9' }])
  })

  it('an empty chunk changes nothing, even right after a trailing CR', () => {
    const p = new SseParser()
    expect(p.push('event: a\r')).toEqual([])
    expect(p.push('')).toEqual([])
    expect(p.push('\ndata: {}\n\n')).toEqual([{ event: 'a', data: '{}' }])
  })

  it('an id containing NUL is ignored; an empty id is kept as empty', () => {
    expect(parse('id: a\0b\nevent: x\ndata: {}\n\n')).toEqual([{ event: 'x', data: '{}' }])
    expect(parse('id:\nevent: x\ndata: {}\n\n')).toEqual([{ id: '', event: 'x', data: '{}' }])
  })

  it('a line without a colon is a field with an empty value', () => {
    expect(parse('event: x\ndata\n\n')).toEqual([{ event: 'x', data: '' }])
  })

  it('handles any chunking, and CRLF and CR line ends', () => {
    expect(parse('ev', 'ent: a\nda', 'ta: {}\n', '\n')).toEqual([{ event: 'a', data: '{}' }])
    expect(parse('event: a\r\ndata: {}\r\n\r\n')).toEqual([{ event: 'a', data: '{}' }])
    expect(parse('event: a\rdata: {}\r\r')).toEqual([{ event: 'a', data: '{}' }])
    // A CRLF split across chunks is one line end, not a CR and then an empty line.
    expect(parse('event: a\r', '\ndata: {}\r', '\n\r', '\n')).toEqual([{ event: 'a', data: '{}' }])
  })

  it('holds an unfinished block until its blank line', () => {
    const p = new SseParser()
    expect(p.push('event: a\ndata: {}\n')).toEqual([])
    expect(p.push('\nevent: b\ndata: {}\n\n')).toEqual([
      { event: 'a', data: '{}' },
      { event: 'b', data: '{}' },
    ])
  })
})
