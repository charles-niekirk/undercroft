import { describe, expect, expectTypeOf, it } from "vitest";

import {
  type CatchCard,
  IncompleteStreamError,
  MAX_SSE_BYTES,
  type PropertyReport,
  type ReportStreamEvent,
  type Severity,
  SseLimitError,
  UndercroftError,
  UnexpectedResponseError,
  createClient,
  parseSse,
  type components,
} from "./index.js";

const KEY = "uc_live_000000000000_test";
const enc = new TextEncoder();

function bodyOf(chunks: string[]): ReadableStream<Uint8Array> {
  return new ReadableStream({
    start(controller) {
      for (const chunk of chunks) controller.enqueue(enc.encode(chunk));
      controller.close();
    },
  });
}

function sse(chunks: string[], status = 200): Response {
  return new Response(bodyOf(chunks), {
    status,
    headers: { "content-type": "text/event-stream" },
  });
}

function problem(status: number, slug: string, headers: Record<string, string> = {}): Response {
  return new Response(
    JSON.stringify({ type: `urn:undercroft:problem:${slug}`, title: slug, status }),
    { status, headers: { "content-type": "application/problem+json", ...headers } },
  );
}

const card = (id: string, severity: Severity = "INFO"): CatchCard => ({
  id,
  category: "ENVIRONMENT",
  severity,
  title: "A card",
  summary: "Made-up finding.",
  caveats: [],
  provenance: {
    source_id: "DEFRA_NOISE",
    source_dataset: "Made-up dataset",
    source_url: "https://example.invalid/",
    licence: "OGL-UK-3.0",
    cached: false,
    stale: false,
  },
});

const summary = {
  query: { postcode: "ZZ1 1ZZ" },
  generated_at: "2026-12-11T09:30:01Z",
  card_ids: ["environment.noise"],
};

const ev = (name: string, data: unknown) => `event: ${name}\ndata: ${JSON.stringify(data)}\n\n`;

async function collect(it: AsyncIterable<ReportStreamEvent>): Promise<ReportStreamEvent[]> {
  const out: ReportStreamEvent[] = [];
  for await (const e of it) out.push(e);
  return out;
}

describe("parseSse", () => {
  async function events(chunks: string[]) {
    const out = [];
    for await (const e of parseSse(bodyOf(chunks))) out.push(e);
    return out;
  }

  it("drops comment lines and joins data lines", async () => {
    expect(await events([":\n\nevent: card\ndata: a\ndata: b\n\n"])).toEqual([
      { event: "card", data: "a\nb" },
    ]);
  });

  it("handles CRLF and events split across chunks, even mid-CRLF", async () => {
    const wire = "event: card\r\ndata: {\"x\":1}\r\n\r\nevent: summary\r\ndata: 2\r\n\r\n";
    for (let cut = 1; cut < wire.length; cut += 1) {
      expect(await events([wire.slice(0, cut), wire.slice(cut)])).toEqual([
        { event: "card", data: '{"x":1}' },
        { event: "summary", data: "2" },
      ]);
    }
  });

  it("cancels the body when the caller stops early", async () => {
    let cancelled = false;
    const body = new ReadableStream<Uint8Array>({
      start(c) {
        c.enqueue(enc.encode("event: card\ndata: a\n\n"));
      },
      cancel() {
        cancelled = true;
      },
    });
    for await (const _ of parseSse(body)) break;
    expect(cancelled).toBe(true);
  });

  it("refuses a line or an event past the limit", async () => {
    const huge = "x".repeat(MAX_SSE_BYTES + 1);
    await expect(events(["data: " + huge])).rejects.toBeInstanceOf(SseLimitError);
    const lines = Array.from({ length: 5 }, () => `data: ${"x".repeat(MAX_SSE_BYTES / 4)}\n`);
    await expect(events(lines)).rejects.toBeInstanceOf(SseLimitError);
  });

  it("decodes multi-byte characters split across chunks", async () => {
    const bytes = enc.encode("event: card\ndata: £\n\n");
    const body = new ReadableStream<Uint8Array>({
      start(c) {
        c.enqueue(bytes.slice(0, 20));
        c.enqueue(bytes.slice(20));
        c.close();
      },
    });
    const out = [];
    for await (const e of parseSse(body)) out.push(e);
    expect(out).toEqual([{ event: "card", data: "£" }]);
  });

  it("discards an event the stream cut off", async () => {
    expect(await events(["event: card\ndata: a\n\nevent: card\ndata: b"])).toEqual([
      { event: "card", data: "a" },
    ]);
  });
});

describe("streamReport", () => {
  const client = (fetchImpl: typeof fetch) =>
    createClient({ baseUrl: "http://localhost:8080/", apiKey: KEY, fetch: fetchImpl });

  it("yields cards then the summary, and sends the key and query", async () => {
    let seen: Request | undefined;
    const fetchImpl: typeof fetch = async (input, init) => {
      seen = new Request(input, init);
      return sse([ev("card", card("environment.noise", "AMBER")), ":\n\n", ev("summary", summary)]);
    };

    const events = await collect(
      client(fetchImpl).streamReport({ postcode: "ZZ1 1ZZ", uprn: "900000000001" }),
    );

    expect(events.map((e) => e.type)).toEqual(["card", "summary"]);
    expect(seen?.url).toBe(
      "http://localhost:8080/v1/report/stream?postcode=ZZ1+1ZZ&uprn=900000000001",
    );
    expect(seen?.headers.get("authorization")).toBe(`Bearer ${KEY}`);
    expect(seen?.headers.get("accept")).toBe("text/event-stream");
  });

  it("treats a stream that ends without a summary as a failed report", async () => {
    const c = client(async () => sse([ev("card", card("environment.noise"))]));
    await expect(collect(c.streamReport({ postcode: "ZZ1 1ZZ" }))).rejects.toBeInstanceOf(
      IncompleteStreamError,
    );
  });

  it("throws the problem from an error event", async () => {
    const wire = ev("card", card("environment.noise")) +
      ev("error", { type: "urn:undercroft:problem:internal", title: "Internal", status: 500 });
    const c = client(async () => sse([wire]));
    const error = await collect(c.streamReport({ postcode: "ZZ1 1ZZ" })).catch((e) => e);
    expect(error).toBeInstanceOf(UndercroftError);
    expect(error.slug).toBe("internal");
  });

  it("throws a refusal before the stream with its Retry-After", async () => {
    const c = client(async () => problem(429, "rate-limited", { "retry-after": "7" }));
    const error = await collect(c.streamReport({ postcode: "ZZ1 1ZZ" })).catch((e) => e);
    expect(error).toBeInstanceOf(UndercroftError);
    expect(error).toMatchObject({ status: 429, slug: "rate-limited", retryAfterSeconds: 7 });
  });

  it("closes the connection when the caller breaks out of the stream", async () => {
    let cancelled = false;
    const body = new ReadableStream<Uint8Array>({
      start(c) {
        c.enqueue(enc.encode(ev("card", card("environment.noise"))));
      },
      cancel() {
        cancelled = true;
      },
    });
    const c = client(
      async () => new Response(body, { headers: { "content-type": "text/event-stream" } }),
    );
    for await (const e of c.streamReport({ postcode: "ZZ1 1ZZ" })) {
      expect(e.type).toBe("card");
      break;
    }
    expect(cancelled).toBe(true);
  });

  it("rejects a 2xx that is not an event stream", async () => {
    const c = client(
      async () => new Response("<html>login</html>", { headers: { "content-type": "text/html" } }),
    );
    const error = await collect(c.streamReport({ postcode: "ZZ1 1ZZ" })).catch((e) => e);
    expect(error).toBeInstanceOf(UnexpectedResponseError);
    expect(error.contentType).toBe("text/html");
  });

  it("skips events it does not know", async () => {
    const c = client(async () => sse([ev("future", {}), ev("summary", summary)]));
    const events = await collect(c.streamReport({ postcode: "ZZ1 1ZZ" }));
    expect(events.map((e) => e.type)).toEqual(["summary"]);
  });

  it("cancels with the caller's signal", async () => {
    const controller = new AbortController();
    const c = client(async (_input, init) => {
      expect(init?.signal).toBe(controller.signal);
      return sse([ev("summary", summary)]);
    });
    await collect(c.streamReport({ postcode: "ZZ1 1ZZ" }, { signal: controller.signal }));
  });
});

describe("api client", () => {
  it("sends the key as a bearer token on REST calls", async () => {
    let seen: Request | undefined;
    const c = createClient({
      baseUrl: "http://localhost:8080",
      apiKey: KEY,
      fetch: async (input, init) => {
        seen = new Request(input, init);
        return Response.json({ sources: [] });
      },
    });

    const { data } = await c.api.GET("/v1/sources");

    expect(data).toEqual({ sources: [] });
    expect(seen?.headers.get("authorization")).toBe(`Bearer ${KEY}`);
  });

  it("sends no Authorization header without a key", async () => {
    let seen: Request | undefined;
    const c = createClient({
      baseUrl: "http://localhost:8080",
      fetch: async (input, init) => {
        seen = new Request(input, init);
        return Response.json({ sources: [] });
      },
    });
    await c.api.GET("/v1/sources");
    expect(seen?.headers.has("authorization")).toBe(false);
  });

  it("posts the UPRN as a string and returns problems as typed errors", async () => {
    let body: unknown;
    const c = createClient({
      baseUrl: "http://localhost:8080",
      apiKey: KEY,
      fetch: async (input, init) => {
        body = await new Request(input, init).json();
        return problem(503, "report-expiring", { "retry-after": "120" });
      },
    });

    const { data, error, response } = await c.api.POST("/v1/reports", {
      body: { postcode: "ZZ1 1ZZ", uprn: "900000000001" },
    });

    expect(body).toEqual({ postcode: "ZZ1 1ZZ", uprn: "900000000001" });
    expect(data).toBeUndefined();
    expect(error?.type).toBe("urn:undercroft:problem:report-expiring");
    expect(response.headers.get("retry-after")).toBe("120");
  });
});

describe("generated types", () => {
  it("keep UPRNs as strings", () => {
    type Query = components["schemas"]["ReportQuery"];
    expectTypeOf<NonNullable<Query["uprn"]>>().toEqualTypeOf<string>();
    expectTypeOf<components["schemas"]["Uprn"]>().toEqualTypeOf<string>();
    expectTypeOf<PropertyReport["query"]["uprn"]>().toEqualTypeOf<string | null | undefined>();
  });

  it("names the severities the API sends today", () => {
    expectTypeOf<Severity>().toEqualTypeOf<"RED" | "AMBER" | "INFO" | "CLEAR" | "UNAVAILABLE">();
  });
});
