/** One Server-Sent Event, as the stream sent it. */
export interface SseEvent {
  /** The `event:` field; `message` when the event named none. */
  event: string;
  /** The `data:` lines joined by newlines. */
  data: string;
}

/** The most one unfinished line, or one event's data, may hold: 1 MiB. */
export const MAX_SSE_BYTES = 1024 * 1024;

/** The stream sent a line or an event larger than `MAX_SSE_BYTES`. Treat the report as failed. */
export class SseLimitError extends Error {
  constructor() {
    super(`the report stream sent more than ${MAX_SSE_BYTES} bytes without ending a line or an event`);
    this.name = "SseLimitError";
  }
}

/**
 * Parses a Server-Sent Events byte stream into events.
 *
 * Follows the WHATWG rules the API relies on: lines end in LF, CRLF or CR; a blank
 * line ends an event; lines that start with `:` are comments (the API's keep-alives)
 * and are dropped; an event with no `data:` line is dropped. `id:` and `retry:` are
 * ignored, since the API sets neither.
 *
 * Stopping early (a `break` in the caller's `for await`) cancels the stream, which closes
 * the connection. A line or event over `MAX_SSE_BYTES` throws `SseLimitError`.
 */
export async function* parseSse(
  body: ReadableStream<Uint8Array>,
): AsyncGenerator<SseEvent, void, undefined> {
  const reader = body.getReader();
  const decoder = new TextDecoder();
  let pending = "";
  let event = "";
  let data: string[] = [];
  let firstChunk = true;
  let dataSize = 0;
  let finished = false;

  const dispatch = (): SseEvent | undefined => {
    const out = data.length > 0 ? { event: event || "message", data: data.join("\n") } : undefined;
    event = "";
    data = [];
    dataSize = 0;
    return out;
  };

  const handleLine = (line: string): SseEvent | undefined => {
    if (line === "") return dispatch();
    if (line.startsWith(":")) return undefined;
    const colon = line.indexOf(":");
    const field = colon === -1 ? line : line.slice(0, colon);
    let value = colon === -1 ? "" : line.slice(colon + 1);
    if (value.startsWith(" ")) value = value.slice(1);
    if (field === "event") event = value;
    else if (field === "data") {
      dataSize += value.length;
      if (dataSize > MAX_SSE_BYTES) throw new SseLimitError();
      data.push(value);
    }
    return undefined;
  };

  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) {
        finished = true;
        break;
      }
      let text = decoder.decode(value, { stream: true });
      if (firstChunk) {
        text = text.replace(/^﻿/, "");
        firstChunk = false;
      }
      pending += text;
      // A lone CR at the end of a chunk may be the first half of a CRLF: wait for more.
      const complete = pending.endsWith("\r") ? pending.slice(0, -1) : pending;
      const lines = complete.split(/\r\n|\n|\r/);
      pending = (lines.pop() ?? "") + pending.slice(complete.length);
      if (pending.length > MAX_SSE_BYTES) throw new SseLimitError();
      for (const line of lines) {
        const out = handleLine(line);
        if (out) yield out;
      }
    }
    // The stream ended mid-line or mid-event. By the spec an unfinished event is
    // discarded; the caller turns a missing `summary` into a failed report.
  } finally {
    // Left early, or failed: close the connection rather than leave the server sending.
    if (!finished) await reader.cancel().catch(() => undefined);
    reader.releaseLock();
  }
}
