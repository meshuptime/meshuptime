/** A dispatched Server-Sent Event. `id` is the last event id seen so far ("" before any). */
export interface SseMessage {
  id: string;
  event: string;
  data: string;
}

export interface SseHandlers {
  onMessage(message: SseMessage): void;
  /** The server's `retry:` field: the reconnection time in milliseconds. */
  onRetry?(ms: number): void;
  /** A comment line arrived (the server's keep-alive). */
  onComment?(): void;
}

/**
 * An incremental parser for the `text/event-stream` format, following the WHATWG rules: lines end
 * with LF, CRLF or CR, a line starting with `:` is a comment, `data:` lines are joined with `\n`,
 * and an event without data is not dispatched. Feed it decoded text in chunks of any size.
 */
export class SseParser {
  private buffer = "";
  private started = false;
  private skipLf = false;
  private data = "";
  private hasData = false;
  private event = "";
  private id = "";

  constructor(private readonly handlers: SseHandlers) {}

  push(chunk: string): void {
    let text = chunk;
    if (!this.started && text.length > 0) {
      this.started = true;
      if (text.startsWith("﻿")) text = text.slice(1);
    }
    if (this.skipLf && text.length > 0) {
      this.skipLf = false;
      if (text.startsWith("\n")) text = text.slice(1);
    }
    this.buffer += text;
    let start = 0;
    for (let i = 0; i < this.buffer.length; i++) {
      const ch = this.buffer[i];
      if (ch !== "\n" && ch !== "\r") continue;
      this.line(this.buffer.slice(start, i));
      if (ch === "\r") {
        if (i + 1 < this.buffer.length) {
          if (this.buffer[i + 1] === "\n") i++;
        } else {
          this.skipLf = true; // a CRLF split across chunks
        }
      }
      start = i + 1;
    }
    this.buffer = this.buffer.slice(start);
  }

  private line(line: string): void {
    if (line === "") return this.dispatch();
    if (line.startsWith(":")) return this.handlers.onComment?.();
    const colon = line.indexOf(":");
    const field = colon === -1 ? line : line.slice(0, colon);
    let value = colon === -1 ? "" : line.slice(colon + 1);
    if (value.startsWith(" ")) value = value.slice(1);
    switch (field) {
      case "event":
        this.event = value;
        break;
      case "data":
        this.data += `${value}\n`;
        this.hasData = true;
        break;
      case "id":
        if (!value.includes("\0")) this.id = value;
        break;
      case "retry":
        if (/^[0-9]+$/.test(value)) this.handlers.onRetry?.(Number(value));
        break;
    }
  }

  private dispatch(): void {
    const { hasData, data, event, id } = this;
    this.data = "";
    this.hasData = false;
    this.event = "";
    if (!hasData) return;
    this.handlers.onMessage({
      id,
      event: event === "" ? "message" : event,
      data: data.slice(0, -1),
    });
  }
}
