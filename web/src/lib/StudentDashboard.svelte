<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import { page } from "$app/state";
  import { attach, reactive } from "@nrynss/chaaya/svelte";
  import { createLive, type Snapshot } from "./live";
  import { countByStatus, statusLabel, verdict, when } from "./format";
  import StatusBadge from "./StatusBadge.svelte";
  import { STATUSES } from "./types";

  let { student }: { student: string } = $props();

  let snapshot = $state.raw<Snapshot | null>(null);
  let failure = $state<{ code: string; message: string } | null>(null);

  const selected = $derived(page.url.searchParams.get("concept"));

  // The student never changes for one instance: the route keys this component on it.
  const live = untrack(() =>
    createLive({
      student,
      selected: () => selected,
      onSnapshot: (s) => {
        snapshot = s;
        failure = null;
      },
      onError: (e) => {
        const err = e as { code?: string; message?: string };
        failure = { code: err.code ?? "error", message: err.message ?? String(e) };
      }
    })
  );
  attach(live.stream);
  // The first read does not wait for the stream: if the stream is refused (an unknown student)
  // there is no catch-up, and the page must still say why. A newer refresh supersedes this one.
  void live.refresh();
  onDestroy(() => live.dispose());
  const stream = reactive(live.stream);

  // Read the detail again when another concept is chosen (the stream's own open covers the first).
  let shown = untrack(() => selected);
  $effect(() => {
    const now = selected;
    if (now !== shown) {
      shown = now;
      void live.refresh();
    }
  });

  const counts = $derived(countByStatus(snapshot?.concepts.concepts ?? []));
  const connection = $derived(stream.connection);
  const detail = $derived(snapshot?.detail ?? null);
  const names = $derived(
    new Map((snapshot?.concepts.concepts ?? []).map((c) => [c.id, c.name] as const))
  );
  const nameOf = (id: string) => names.get(id) ?? id;
  const href = (id: string) => `/students/${encodeURIComponent(student)}?concept=${encodeURIComponent(id)}`;
</script>

<svelte:head>
  <title>{student} · Keystone</title>
</svelte:head>

<div class="heading">
  <h1>{student}</h1>
  <p class="conn" role="status" data-connection={connection}>
    <span class="dot" aria-hidden="true"></span>
    {connection === "live" ? "Live" : connection}
  </p>
</div>

{#if failure && !snapshot}
  <p class="problem" role="alert" data-testid="failure">
    {failure.code === "not_found" ? `No student called “${student}”.` : `Could not load: ${failure.message}`}
    <a href="/">Back to students</a>
  </p>
{:else if !snapshot}
  <p class="muted">Loading…</p>
{:else}
  {#if failure}
    <p class="problem" role="alert">Showing the last data we got. Latest refresh failed: {failure.message}</p>
  {/if}

  <section aria-label="Summary" class="summary">
    {#each STATUSES as status (status)}
      <div class="tile">
        <span class="n num" data-testid={`count-${status}`}>{counts[status] ?? 0}</span>
        <span class="l">{statusLabel(status)}</span>
      </div>
    {/each}
  </section>

  <div class="grid">
    <section aria-labelledby="concepts-h" class="panel">
      <h2 id="concepts-h">Concepts</h2>
      {#if snapshot.concepts.concepts.length === 0}
        <p class="muted">No concepts yet.</p>
      {:else}
        <table>
          <thead>
            <tr><th scope="col">Concept</th><th scope="col">Status</th><th scope="col" class="r">Rests on it</th></tr>
          </thead>
          <tbody>
            {#each snapshot.concepts.concepts as c (c.id)}
              <tr data-testid={`concept-${c.id}`}>
                <th scope="row">
                  <a href={href(c.id)} aria-current={selected === c.id ? "true" : undefined}>{c.name}</a>
                </th>
                <td><StatusBadge status={c.status} /></td>
                <td class="r num">{c.dependents}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/if}
    </section>

    <section aria-labelledby="detail-h" class="panel">
      <h2 id="detail-h">{detail ? detail.concept.name : "Concept"}</h2>
      {#if !detail}
        <p class="muted">Choose a concept to see its prerequisites and history.</p>
      {:else}
        <p><StatusBadge status={detail.concept.status} /></p>
        <p>{detail.concept.description}</p>
        <dl>
          <dt>Last correct</dt>
          <dd>{when(detail.concept.last_correct_at)}</dd>
          <dt>Mastered</dt>
          <dd>{when(detail.concept.mastered_at)}</dd>
          <dt>Review interval</dt>
          <dd class="num">{detail.concept.review_interval_days} days</dd>
          <dt>Questions</dt>
          <dd class="num">{detail.concept.questions}</dd>
        </dl>

        <h3>Rests on</h3>
        {#if detail.prerequisites.length === 0}
          <p class="muted">Nothing.</p>
        {:else}
          <ul class="chips">
            {#each detail.prerequisites as r (r.id)}
              <li><a href={href(r.id)}>{r.name ?? r.id}</a> <StatusBadge status={r.status} /></li>
            {/each}
          </ul>
        {/if}

        <h3>Needed by</h3>
        {#if detail.dependents.length === 0}
          <p class="muted">Nothing.</p>
        {:else}
          <ul class="chips">
            {#each detail.dependents as r (r.id)}
              <li><a href={href(r.id)}>{r.name ?? r.id}</a> <StatusBadge status={r.status} /></li>
            {/each}
          </ul>
        {/if}

        <h3>History</h3>
        {#if detail.history.length === 0}
          <p class="muted">No status changes yet.</p>
        {:else}
          <ol class="history">
            {#each detail.history as h (h.id)}
              <li>
                <time datetime={h.at}>{when(h.at)}</time>:
                {statusLabel(h.from)} to {statusLabel(h.to)}. {h.reason}
              </li>
            {/each}
          </ol>
        {/if}
      {/if}
    </section>
  </div>

  <section aria-labelledby="answers-h" class="panel answers">
    <h2 id="answers-h">
      Answers <span class="muted num" data-testid="answers-total">{snapshot.answers.total}</span>
    </h2>
    {#if snapshot.answers.answers.length === 0}
      <p class="muted">No answers yet.</p>
    {:else}
      <table data-testid="answers">
        <thead>
          <tr>
            <th scope="col">When</th><th scope="col">Concept</th><th scope="col">Answer</th><th scope="col">Result</th>
          </tr>
        </thead>
        <tbody>
          {#each snapshot.answers.answers as a (a.id)}
            <tr data-testid={`answer-${a.id}`}>
              <td><time datetime={a.answered_at}>{when(a.answered_at)}</time></td>
              <td>{nameOf(a.concept_id)}</td>
              <td class="verbatim">{a.verbatim}</td>
              <td data-verdict={verdict(a.correct)}>{verdict(a.correct)}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    {/if}
  </section>
{/if}

<style>
  .heading {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 1rem;
    margin-bottom: 1rem;
  }
  .conn {
    margin: 0;
    color: var(--dim);
    display: inline-flex;
    align-items: center;
    gap: 0.4rem;
    font-size: 0.9rem;
  }
  .dot {
    width: 0.6rem;
    height: 0.6rem;
    border-radius: 50%;
    background: var(--faint);
  }
  [data-connection="live"] .dot {
    background: var(--ok);
  }
  [data-connection="reconnecting"] .dot,
  [data-connection="connecting"] .dot {
    background: var(--warn);
  }
  [data-connection="failed"] .dot {
    background: var(--stop);
  }
  .summary {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(7.5rem, 1fr));
    gap: 0.6rem;
    margin-bottom: 1rem;
  }
  .tile {
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: var(--radius-panel);
    padding: 0.6rem 0.8rem;
    display: flex;
    flex-direction: column;
  }
  .tile .n {
    font-size: 1.6rem;
    line-height: 1.2;
  }
  .tile .l {
    color: var(--dim);
    font-size: 0.85rem;
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(20rem, 1fr));
    gap: 1rem;
    margin-bottom: 1rem;
  }
  .panel {
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: var(--radius-panel);
    padding: 1rem 1.1rem;
    min-width: 0;
  }
  .panel h2 {
    font-size: 1.05rem;
    margin-bottom: 0.7rem;
  }
  .panel h3 {
    font-size: 0.9rem;
    color: var(--dim);
    margin: 1rem 0 0.35rem;
  }
  table {
    width: 100%;
    border-collapse: collapse;
  }
  th,
  td {
    text-align: left;
    padding: 0.4rem 0.5rem;
    border-bottom: 1px solid var(--line-soft);
    vertical-align: top;
  }
  thead th {
    color: var(--dim);
    font-size: 0.8rem;
    font-weight: 600;
  }
  tbody th {
    font-weight: 500;
  }
  .r {
    text-align: right;
  }
  .verbatim {
    overflow-wrap: anywhere;
    font-family: var(--font-numeric);
  }
  [data-verdict="correct"] {
    color: var(--ok);
  }
  [data-verdict="incorrect"] {
    color: var(--stop);
  }
  [data-verdict="ungraded"] {
    color: var(--dim);
  }
  dl {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: 0.2rem 1rem;
    margin: 0.5rem 0 0;
  }
  dt {
    color: var(--dim);
  }
  dd {
    margin: 0;
  }
  .chips,
  .history {
    margin: 0;
    padding-left: 1.2rem;
  }
  .muted {
    color: var(--dim);
  }
  .problem {
    color: var(--stop);
  }
</style>
