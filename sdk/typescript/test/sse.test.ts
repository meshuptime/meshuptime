import { describe, expect, it } from "vitest";
import { SseParser, type SseMessage } from "../src/sse.js";

function parse(...chunks: string[]) {
  const messages: SseMessage[] = [];
  const comments: number[] = [];
  const retries: number[] = [];
  const parser = new SseParser({
    onComment: () => void comments.push(1),
    onMessage: (m) => messages.push(m),
    onRetry: (ms) => retries.push(ms),
  });
  for (const chunk of chunks) parser.push(chunk);
  return { messages, retries, comments };
}

describe("SseParser", () => {
  it("parses id, event and data", () => {
    const { messages } = parse("id: 1-2\nevent: monitor.health\ndata: {\"a\":1}\n\n");
    expect(messages).toEqual([{ id: "1-2", event: "monitor.health", data: '{"a":1}' }]);
  });

  it("joins multiple data lines with a newline", () => {
    const { messages } = parse("data: one\ndata: two\ndata:\ndata: four\n\n");
    expect(messages[0]?.data).toBe("one\ntwo\n\nfour");
  });

  it("defaults the event type to message", () => {
    expect(parse("data: x\n\n").messages[0]?.event).toBe("message");
  });

  it("ignores comment lines, including keep-alives", () => {
    const { messages } = parse(": keep-alive\n\n: another\ndata: x\n\n");
    expect(messages).toHaveLength(1);
    expect(messages[0]?.data).toBe("x");
  });

  it("reports each comment line", () => {
    expect(parse(": keep-alive\n\n: x\n", "data: y\n\n").comments).toHaveLength(2);
  });

  it("strips only one leading space from a value", () => {
    expect(parse("data:  two\n\n").messages[0]?.data).toBe(" two");
    expect(parse("data:none\n\n").messages[0]?.data).toBe("none");
  });

  it("treats a line without a colon as a field with an empty value", () => {
    expect(parse("data\n\n").messages[0]?.data).toBe("");
  });

  it("handles LF, CRLF and CR line endings", () => {
    for (const eol of ["\n", "\r\n", "\r"]) {
      const { messages } = parse(`id: 5${eol}event: e${eol}data: d${eol}${eol}`);
      expect(messages, JSON.stringify(eol)).toEqual([{ id: "5", event: "e", data: "d" }]);
    }
  });

  it("does not read a CRLF split across chunks as two line endings", () => {
    const { messages } = parse("data: a\r", "\n\r", "\ndata: b\r\n\r\n");
    expect(messages.map((m) => m.data)).toEqual(["a", "b"]);
  });

  it("assembles an event split anywhere across chunks", () => {
    const text = "id: 9\nevent: x\ndata: hello\n\n";
    for (let i = 1; i < text.length; i++) {
      const { messages } = parse(text.slice(0, i), text.slice(i));
      expect(messages, `split at ${i}`).toEqual([{ id: "9", event: "x", data: "hello" }]);
    }
  });

  it("keeps the last id for later events and ignores an id with NUL", () => {
    const { messages } = parse("id: 1\ndata: a\n\ndata: b\n\nid: bad\0\ndata: c\n\n");
    expect(messages.map((m) => m.id)).toEqual(["1", "1", "1"]);
  });

  it("does not dispatch an event without data, and resets its type", () => {
    const { messages } = parse("event: x\n\ndata: y\n\n");
    expect(messages).toEqual([{ id: "", event: "message", data: "y" }]);
  });

  it("reports retry only for digits", () => {
    const { retries } = parse("retry: 2500\n\nretry: soon\n\nretry: 12x\n\n");
    expect(retries).toEqual([2500]);
  });

  it("drops an event that is not terminated by a blank line", () => {
    expect(parse("data: partial\n").messages).toEqual([]);
  });

  it("ignores a byte order mark at the start", () => {
    expect(parse("﻿data: x\n\n").messages[0]?.data).toBe("x");
  });
});
