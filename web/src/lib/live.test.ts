// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { answersFixture, conceptsFixture, detailFixture, json } from "./fixtures";
import { createLive, shouldPollNow, type Snapshot } from "./live";

const enc = new TextEncoder();

/** A fake server: JSON from handlers, and an SSE stream the test writes frames into. */
function server() {
  let sse!: ReadableStreamDefaultController<Uint8Array>;
  const opened: Array<Record<string, string>> = [];
  const calls: string[] = [];
  const handlers = {
    concepts: () => json(conceptsFixture),
    answers: () => json(answersFixture),
    concept: () => json(detailFixture),
    panels: () => json({
      study: [], risk: [], total_risk: 0, warnings: [], total_load_bearing: 0, due: [],
      total_due: 0, questions: [], history: [], why: null, timezone: "UTC"
    })
  };
  vi.stubGlobal("fetch", async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    if (url.endsWith("/events")) {
      opened.push(Object.fromEntries(new Headers(init?.headers)));
      const stream = new ReadableStream<Uint8Array>({ start: (c) => void (sse = c) });
      return new Response(stream, { headers: { "content-type": "text/event-stream" } });
    }
    calls.push(url);
    if (url.includes("/panels")) return handlers.panels();
    if (url.includes("/answers")) return handlers.answers();
    if (url.includes("/concepts/")) return handlers.concept();
    return handlers.concepts();
  });
  return {
    handlers,
    calls,
    opened,
    /** Exactly the bytes `src/dashboard/mod.rs` writes. */
    ready: () => sse.enqueue(enc.encode(": ready\n\n")),
    change: (kind = "answer") =>
      sse.enqueue(enc.encode(`event: change\ndata: {"student_id":"ann","kind":"${kind}"}\n\n`)),
    resync: () => sse.enqueue(enc.encode("event: resync\ndata: \n\n"))
  };
}

const until = (cond: () => boolean) => vi.waitFor(() => expect(cond()).toBe(true));

/** Overrides document.visibilityState (jsdom), as a tab switch would present it. */
const setVisibility = (v: string) =>
  Object.defineProperty(document, "visibilityState", { configurable: true, get: () => v });

describe("createLive", () => {
  let snapshots: Snapshot[];
  let errors: unknown[];
  let selected: string | null;
  beforeEach(() => {
    snapshots = [];
    errors = [];
    selected = null;
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    setVisibility("visible");
  });

  function start(debounceMs = 10) {
    const live = createLive({
      student: "ann",
      selected: () => selected,
      onSnapshot: (s) => snapshots.push(s),
      onError: (e) => errors.push(e),
      debounceMs
    });
    const stop = live.stream.attach();
    return { live, stop };
  }

  it("reads a snapshot as soon as the stream opens, with no Last-Event-ID", async () => {
    const s = server();
    const { live, stop } = start();
    await until(() => snapshots.length === 1);
    expect(snapshots[0].concepts.concepts).toHaveLength(2);
    expect(snapshots[0].answers.total).toBe(2);
    expect(snapshots[0].detail).toBeNull();
    expect(s.opened).toHaveLength(1);
    expect(s.opened[0]["last-event-id"]).toBeUndefined();
    expect(live.stream.connection).toBe("live");
    stop();
  });

  it("refetches after a change event, and coalesces a burst into one refetch", async () => {
    const s = server();
    const { stop } = start();
    await until(() => snapshots.length === 1);
    s.ready();
    const before = s.calls.length;
    s.change();
    s.change("mastery");
    s.change();
    await until(() => snapshots.length === 2);
    await new Promise((r) => setTimeout(r, 60));
    expect(snapshots).toHaveLength(2);
    expect(s.calls.length - before).toBe(3); // concepts + answers + panels, once
    stop();
  });

  it("refetches on resync, and reads the selected concept's detail", async () => {
    const s = server();
    selected = "ratios";
    const { stop } = start();
    await until(() => snapshots.length === 1);
    expect(snapshots[0].detail?.concept.name).toBe("Ratios");
    s.resync();
    await until(() => snapshots.length === 2);
    stop();
  });

  it("treats a vanished concept as no detail, not a failure", async () => {
    const s = server();
    s.handlers.concept = () => json({ code: "not_found", error: "no concept" }, 404);
    selected = "gone";
    const { stop } = start();
    await until(() => snapshots.length === 1);
    expect(snapshots[0].detail).toBeNull();
    expect(errors).toEqual([]);
    stop();
  });

  it("drops a response that a newer refresh overtook", async () => {
    const s = server();
    const { live, stop } = start();
    await until(() => snapshots.length === 1);
    let release!: () => void;
    const slow = new Promise<void>((r) => (release = r));
    s.handlers.concepts = () => json({ ...conceptsFixture, concepts: [] });
    const first = live.refresh(); // reads the empty list, but we hold it back below
    s.handlers.concepts = () => json(conceptsFixture);
    const second = live.refresh();
    release();
    await slow;
    await Promise.all([first, second]);
    // Only the newest refresh landed (plus the one from opening).
    expect(snapshots.at(-1)?.concepts.concepts).toHaveLength(2);
    expect(snapshots.filter((x) => x.concepts.concepts.length === 0)).toEqual([]);
    stop();
  });

  it("reports a failed refresh and keeps going", async () => {
    const s = server();
    s.handlers.answers = () => json({ code: "internal", error: "internal error" }, 500);
    const { stop } = start();
    await until(() => errors.length === 1);
    expect(errors[0]).toMatchObject({ code: "internal", status: 500 });
    s.handlers.answers = () => json(answersFixture);
    s.ready();
    s.change();
    await until(() => snapshots.length === 1);
    stop();
  });

  it("polls only while visible (#87), and refetches on events again once visible", async () => {
    expect(shouldPollNow("visible")).toBe(true);
    expect(shouldPollNow("hidden")).toBe(false);
    expect(shouldPollNow("prerender")).toBe(false);
    const s = server();
    const { stop } = start();
    await until(() => snapshots.length === 1);
    // A hidden tab: change events arrive but refetch nothing.
    setVisibility("hidden");
    const before = s.calls.length;
    s.change();
    await new Promise((r) => setTimeout(r, 60));
    expect(snapshots).toHaveLength(1);
    expect(s.calls.length).toBe(before);
    // Visible again: the next event refetches as before.
    setVisibility("visible");
    s.change();
    await until(() => snapshots.length === 2);
    stop();
  });

  it("does not let a debounce armed while visible fire after hiding (#87 review)", async () => {
    const s = server();
    const { stop } = start();
    await until(() => snapshots.length === 1);
    const before = s.calls.length;
    s.change(); // arms the 10 ms debounce while visible
    setVisibility("hidden");
    document.dispatchEvent(new Event("visibilitychange"));
    await new Promise((r) => setTimeout(r, 60));
    expect(snapshots).toHaveLength(1);
    expect(s.calls.length).toBe(before);
    stop();
  });

  it("opens no stream while hidden, and catch-up lands once visible (#87 review)", async () => {
    // Chaaya pauses streams in a hidden tab (its own visibility watch), so while hidden
    // there is not even an /events fetch; the catchUp gate in live.ts is defence in depth
    // for a flip landing between pause check and catch-up. Becoming visible resumes the
    // stream and its catch-up reads the snapshot then.
    const s = server();
    setVisibility("hidden");
    const { stop } = start();
    await new Promise((r) => setTimeout(r, 60));
    expect(s.opened).toHaveLength(0);
    expect(snapshots).toHaveLength(0);
    setVisibility("visible");
    document.dispatchEvent(new Event("visibilitychange"));
    await until(() => snapshots.length === 1);
    stop();
  });

  it("does nothing after dispose", async () => {
    const s = server();
    const { live } = start();
    await until(() => snapshots.length === 1);
    live.dispose();
    await live.refresh();
    expect(snapshots).toHaveLength(1);
    expect(live.stream.connection).toBe("closed");
    void s;
  });
});
