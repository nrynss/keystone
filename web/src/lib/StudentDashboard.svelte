<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import { page } from "$app/state";
  import { attach, reactive } from "@nrynss/chaaya/svelte";
  import { createLive, type Snapshot } from "./live";
  import { countByStatus, statusLabel, verdict, when } from "./format";
  import ConceptGraph from "./ConceptGraph.svelte";
  import StatusBadge from "./StatusBadge.svelte";
  import QueryReveal from "./QueryReveal.svelte";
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
  // Time alone can make a review due, without a write or an SSE event.
  const clockRefresh = setInterval(() => void live.refresh(), 60_000);
  onDestroy(() => { clearInterval(clockRefresh); live.dispose(); });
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
  const panels = $derived(snapshot?.panels);
  const firstSlip = $derived(snapshot?.concepts.concepts.find(c => c.status === "slipped"));
  const firstStoredDue = $derived(snapshot?.concepts.concepts.find(c => c.status === "due"));
  const firstStudyItem = $derived(panels?.study[0]);
  const progress = $derived.by(() => {
    const days = new Map<string, { mastered: number; lost: number }>();
    for (const h of panels?.history ?? []) {
      const gained = h.to === "mastered" && h.from !== "due";
      const lost = h.to === "slipped" && (h.from === "mastered" || h.from === "due");
      if (!gained && !lost) continue;
      const day = h.day;
      const counts = days.get(day) ?? { mastered: 0, lost: 0 };
      if (gained) counts.mastered++;
      if (lost) counts.lost++;
      days.set(day, counts);
    }
    return [...days].sort(([a], [b]) => a.localeCompare(b));
  });
  const prompts = $derived(new Map((panels?.questions ?? []).map(q => [q.id, q.prompt])));
  const latest = $derived(panels?.history.filter(h => h.concept_id === selected).at(-1));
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
    {#if panels}<div class="summary-query"><QueryReveal {panels} names={["list_concepts"]} note="Counts group the concept rows by stored status." /></div>{/if}
  </section>

  <section class="panel graph-panel" aria-labelledby="graph-h">
    <h2 id="graph-h">Concept graph</h2>
    <ConceptGraph concepts={snapshot.concepts.concepts} edges={snapshot.concepts.edges} riskIds={panels?.risk_ids ?? []} {student} {selected} />
    {#if panels}
      <QueryReveal
        {panels}
        names={["list_concepts", "list_requires", ...(firstSlip ? ["load_bearing", "dependent_layer", "read_concept"] : [])]}
        concept={firstSlip?.id}
        frontier={firstSlip ? [firstSlip.id] : []}
        note={firstSlip
          ? "The first two reads supply the nodes and edges. The graph marks mastered concepts reached from slipped prerequisites. Start dependent_layer at the example slipped ID and repeat with each unvisited layer until empty. Use each slipped ID as a starting point to reproduce all risk markers."
          : "The first two reads supply the nodes and edges. Risk markers appear when a mastered concept depends on a slipped prerequisite."}
      />
    {/if}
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
      {#if panels}<QueryReveal {panels} names={["list_concepts"]} note="These are the displayed concept rows; dependents is the stored transitive count." />{/if}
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

        <h3>Why this status</h3>
        {#if panels?.why}
          {@const g = panels.why.gates}
          <ul>
            <li>{g.distinct_days.met ? "Met" : "Not met"}: distinct days {g.distinct_days.current} / {g.distinct_days.required}</li>
            <li>{g.distinct_questions.met ? "Met" : "Not met"}: distinct questions {g.distinct_questions.current} / {g.distinct_questions.required}</li>
            <li>{g.spread.met ? "Met" : "Not met"}: spread {g.spread.current_secs} / {g.spread.required_secs} seconds</li>
            <li>{g.score.mastered_met ? "Met" : "Not met"}: mastery score {g.score.current} / {g.score.required_mastered}</li>
            <li>{g.cooldown.in_cooldown ? `Cooldown until ${when(g.cooldown.cooldown_until)}` : "No active cooldown"}</li>
          </ul>
          {#each panels.why.blocking_chains as chain}<p>Blocked: {chain.map(nameOf).join(" → ")}</p>{/each}
        {/if}
        {#if latest}<p>At the latest status change: score {latest.score}, {latest.distinct_questions} distinct questions, {latest.distinct_days} distinct days, spread {latest.spread_met ? "met" : "not met"}; cooldown until {when(latest.cooldown_until)}.</p>{/if}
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
      {#if panels && detail}
        <QueryReveal
          {panels}
          concept={detail.concept.id}
          frontier={[detail.concept.id]}
          names={["read_concept", "concept_history", "prerequisite_layer", "dependent_layer", "why", "questions_evidence", "mastery_subject_start", "mastery_timeline"]}
          note="The selected concept and its history come from direct reads. Repeat each layer query with newly reached, unvisited IDs and keep the first via per ID for shortest paths. Keystone calculates mastery gates and cooldown from evidence, history, subject start, and snapshot time. Blocking chains follow prerequisite links, and the latest status change comes from mastery_timeline."
        />
      {/if}
    </section>
  </div>

  {#if panels}
    <div class="grid">
      <section class="panel" aria-labelledby="study-h">
        <h2 id="study-h">Study next</h2>
        {#if !panels.study.length}
          <p class="muted">Nothing to study right now.</p>
        {:else}
          <ol>
            {#each panels.study as item}
              <li>
                <a href={href(item.concept_id)}>{item.name}</a> — {item.explanation}
                {#if item.rests_on_path.length}
                  <p>Path: {item.rests_on_path.join(" → ")}</p>
                {/if}
              </li>
            {/each}
          </ol>
        {/if}
        <QueryReveal
          {panels}
          frontier={firstStudyItem ? [firstStudyItem.concept_id] : []}
          names={[
            "due_for_review",
            panels.projected_due_ids.length ? "next_to_study_projected" : "next_to_study",
            ...(firstStudyItem ? ["list_dependents", "dependent_layer"] : [])
          ]}
          note="due_for_review supplies projected due IDs at the snapshot time. The panel takes the first five ordered study rows. To reproduce paths, walk dependent_layer from each displayed ID. Keystone uses list_dependents and the walk to choose a path and formats the explanation using the snapshot time."
        />
      </section>
      <section class="panel" aria-labelledby="risk-h">
        <h2 id="risk-h">At risk and due</h2>
        <h3>At risk ({panels.total_risk})</h3>
        {#if !panels.risk.length}
          <p class="muted">No concepts at risk.</p>
        {:else}
          <ul>
            {#each panels.risk as risk}
              <li>
                <a href={href(risk.concept_id)}>{risk.name}</a>
                {#each risk.slipped_prerequisites as cause}
                  <p>{cause.path.map(nameOf).join(" → ")}</p>
                {/each}
              </li>
            {/each}
          </ul>
        {/if}
        {#if panels.risk.length < panels.total_risk}
          <p class="muted">Showing {panels.risk.length} of {panels.total_risk} at-risk concepts.</p>
        {/if}
        {#if panels.warnings.length}
          <h3>Load-bearing warnings ({panels.total_load_bearing})</h3>
        {/if}
        {#each panels.warnings as warning}
          <p><a href={href(warning.concept_id)}>{warning.name}</a>
            ({statusLabel(warning.status)}): {warning.message}</p>
        {/each}
        {#if panels.warnings.length < panels.total_load_bearing}
          <p class="muted">Showing {panels.warnings.length} of {panels.total_load_bearing} warnings.</p>
        {/if}
        <h3>Due for review ({panels.total_due})</h3>
        {#if !panels.due.length}
          <p class="muted">Nothing due.</p>
        {:else}
          <ul>
            {#each panels.due as due}
              <li><a href={href(due.concept_id)}>{due.name}</a> — {when(due.due_at)}</li>
            {/each}
          </ul>
        {/if}
        <QueryReveal
          label="Show at-risk and warning queries"
          {panels}
          concept={firstSlip?.id}
          frontier={firstSlip ? [firstSlip.id] : []}
          names={["list_concepts", "load_bearing", ...(firstSlip ? ["dependent_layer", "read_concept"] : [])]}
          note="Walk dependent_layer from each slipped concept with newly reached, unvisited IDs. Keystone groups mastered results and shortest paths, sorts by dependents then ID, and shows up to 20. The warnings come from load_bearing. read_concept supplies a missing slip timestamp."
        />
        <QueryReveal
          label="Show due queries"
          {panels}
          concept={firstStoredDue?.id}
          names={[
            "list_concepts",
            "due_for_review",
            ...(firstStoredDue ? ["read_concept", "questions_evidence", "concept_history", "mastery_subject_start"] : [])
          ]}
          note="Keystone combines stored due concepts and elapsed reviews at the snapshot time, sorts them by dependents then ID, and shows up to 20. Stored due dates are evaluated from the concept, evidence, history, and subject start. For those reads, substitute the ID of each stored due concept."
        />
      </section>
      <section class="panel" aria-labelledby="progress-h">
        <h2 id="progress-h">Progress over time</h2>
        <p class="muted">Mastery gains and slips by study day ({panels.timezone}).</p>
        {#if !progress.length}
          <p class="muted">No mastery gained or lost yet.</p>
        {:else}
          <table>
            <thead><tr><th scope="col">Local date</th><th scope="col">Mastered</th><th scope="col">Mastery lost</th></tr></thead>
            <tbody>
              {#each progress as [day, counts]}
                <tr><th scope="row">{day}</th><td>{counts.mastered}</td><td>{counts.lost}</td></tr>
              {/each}
            </tbody>
          </table>
        {/if}
        <QueryReveal {panels} names={["mastery_timeline", "meta_read"]} note="Convert each change timestamp to the store timezone, then group by local day. Count transitions to mastered except from due as gains, and transitions from mastered or due to slipped as losses." />
      </section>
    </div>
  {/if}
  <section aria-labelledby="answers-h" class="panel answers">
    <h2 id="answers-h">
      Evidence <span class="muted num" data-testid="answers-total">{snapshot.answers.total}</span>
    </h2>
    {#if snapshot.answers.total > snapshot.answers.answers.length}<p class="muted">Showing the latest {snapshot.answers.answers.length} of {snapshot.answers.total} answers.</p>{/if}
    {#if snapshot.answers.answers.length === 0}
      <p class="muted">No answers yet.</p>
    {:else}
      <table data-testid="answers">
        <thead>
          <tr>
            <th scope="col">When</th><th scope="col">Concept</th><th scope="col">Question</th><th scope="col">Answer</th><th scope="col">Grader</th><th scope="col">Result</th>
          </tr>
        </thead>
        <tbody>
          {#each snapshot.answers.answers as a (a.id)}
            <tr data-testid={`answer-${a.id}`}>
              <td><time datetime={a.answered_at}>{when(a.answered_at)}</time></td>
              <td>{nameOf(a.concept_id)}</td>
              <td>{prompts.get(a.question_id) ?? a.question_id}</td>
              <td class="verbatim">{a.verbatim}</td>
              <td>{a.grader}</td>
              <td data-verdict={verdict(a.correct)}>{verdict(a.correct)}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    {/if}
    {#if panels}<QueryReveal {panels} names={["list_answers", "list_questions", "list_concepts"]} note="list_answers is newest first. The panel shows the latest 100 answers and reports the full count. It joins question prompts and concept names by ID from the other reads." />{/if}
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
  .summary-query { grid-column: 1 / -1; }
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
  .graph-panel { margin-bottom: 1rem; }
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
