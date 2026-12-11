import { createEventStream, type EventStream } from "@nrynss/chaaya/sse";
import * as client from "./client";
import type { AnswersResponse, ConceptDetail, ConceptsResponse } from "./types";

/** Everything the dashboard shows for one student, read in one go. */
export interface Snapshot {
  concepts: ConceptsResponse;
  answers: AnswersResponse;
  /** The selected concept, or null when none is selected or it no longer exists. */
  detail: ConceptDetail | null;
  panels: import("./types").Panels;
}

export interface LiveOptions {
  student: string;
  /** The concept whose detail to read, read again on every refresh. */
  selected: () => string | null;
  onSnapshot: (snapshot: Snapshot) => void;
  onError: (error: unknown) => void;
  /** How long to wait for more events before refetching. Default 100 ms. */
  debounceMs?: number;
  answerLimit?: number;
}

/**
 * Whether background work may fetch now (#87): only a visible tab polls or refetches on
 * events. A hidden tab's snapshot would not be seen, and several open tabs polling in
 * lockstep multiply the server's read load for nothing; the page refetches the moment the
 * tab becomes visible again (`visibilitychange` in the component), and the event stream's
 * catch-up covers anything missed meanwhile.
 */
export function shouldPollNow(visibilityState: string): boolean {
  return visibilityState === "visible";
}

export interface Live {
  /** The Chaaya event stream. Attach it with `attach(stream)` from `@nrynss/chaaya/svelte`. */
  stream: EventStream;
  /** Refetch now. A newer refresh supersedes an older one still in flight. */
  refresh(): Promise<void>;
  /** Stop everything: the stream, the pending refetch and any request in flight. */
  dispose(): void;
}

/**
 * Keeps one student's view fresh.
 *
 * The server publishes a `change` event after each commit and keeps no replay buffer, so the
 * events are only a hint to refetch the read-only JSON. That makes recovery trivial: Chaaya
 * calls `catchUp` on every successful open, first connect and each reconnect, and the answer to
 * "what did I miss" is always a fresh read. Events that arrive close together are coalesced
 * into one refetch, and a response that was overtaken by a newer refresh is dropped.
 */
export function createLive(options: LiveOptions): Live {
  const { student, answerLimit = 100, debounceMs = 100 } = options;
  let generation = 0;
  let inflight: AbortController | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let disposed = false;

  async function refresh(): Promise<void> {
    if (disposed) return;
    const mine = ++generation;
    inflight?.abort();
    const controller = new AbortController();
    inflight = controller;
    const { signal } = controller;
    try {
      const selected = options.selected();
      const [concepts, answers, panels, detail] = await Promise.all([
        client.concepts(student, signal),
        client.answers(student, answerLimit, signal),
        client.panels(student, selected, signal),
        selected
          ? client.concept(student, selected, signal).catch((e: unknown) => {
              // A concept that is gone is not a failure of the whole view.
              if (e instanceof Error && "code" in e && e.code === "not_found") return null;
              throw e;
            })
          : Promise.resolve(null)
      ]);
      if (mine === generation && !disposed) options.onSnapshot({ concepts, answers, detail, panels });
    } catch (error) {
      // An aborted request was superseded or disposed: not an error.
      if (mine === generation && !disposed && !signal.aborted) options.onError(error);
    }
  }

  function schedule(): void {
    if (disposed || timer !== undefined) return;
    // A hidden tab does not refetch on events (#87): becoming visible refetches then.
    if (typeof document !== "undefined" && !shouldPollNow(document.visibilityState)) return;
    timer = setTimeout(() => {
      timer = undefined;
      void refresh();
    }, debounceMs);
  }

  const stream = createEventStream(client.eventsUrl(student), {
    events: ["change", "resync"],
    onFrame: schedule,
    catchUp: refresh
  });

  return {
    stream,
    refresh,
    dispose() {
      disposed = true;
      generation += 1;
      clearTimeout(timer);
      timer = undefined;
      inflight?.abort();
      stream.close();
    }
  };
}
