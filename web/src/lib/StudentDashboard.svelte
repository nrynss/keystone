<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import { page } from "$app/state";
  import { attach, reactive } from "@nrynss/chaaya/svelte";
  import { createLive, type Snapshot } from "./live";
  import {
    ASSISTANT_CTA,
    DEV_DETAILS_KEY,
    blockerSplit,
    buildToday,
    checklistById,
    failureText,
    formatChecklist,
    groupTopics,
    localDay,
    parseDevFlag,
    progressByDay,
    statusLabel,
    topicNotes,
    unlockParts,
    unlocksNext,
    verdict,
    when,
    type TopicRow
  } from "./format";
  import ConceptGraph from "./ConceptGraph.svelte";
  import StatusBadge from "./StatusBadge.svelte";
  import QueryReveal from "./QueryReveal.svelte";

  let { student }: { student: string } = $props();

  // The one developer toggle: off by default, remembered in this browser, and gates every
  // query disclosure on the page. Read once at startup; written back whenever it changes.
  let devOn = $state(
    parseDevFlag((() => {
      try {
        return typeof localStorage === "undefined" ? null : localStorage.getItem(DEV_DETAILS_KEY);
      } catch {
        return null;
      }
    })())
  );
  $effect(() => {
    try {
      localStorage.setItem(DEV_DETAILS_KEY, devOn ? "1" : "0");
    } catch {
      // A browser that refuses storage simply does not remember the toggle.
    }
  });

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

  const connection = $derived(stream.connection);
  const detail = $derived(snapshot?.detail ?? null);
  const panels = $derived(snapshot?.panels);
  const concepts = $derived(snapshot?.concepts.concepts ?? []);
  const edges = $derived(snapshot?.concepts.edges ?? []);
  const firstSlip = $derived(concepts.find(c => c.status === "slipped"));
  const firstStoredDue = $derived(concepts.find(c => c.status === "due"));
  const firstStudyItem = $derived(panels?.study[0]);
  const checklists = $derived(checklistById(panels?.checklists));
  const timezone = $derived(panels?.timezone);
  const todayPlan = $derived.by(() => {
    const p = panels;
    return buildToday({
      concepts,
      study: p?.study ?? [],
      due: p?.due ?? [],
      checklists: p?.checklists,
      answers: snapshot?.answers.answers ?? [],
      nowIso: p?.at ?? new Date().toISOString(),
      timezone: p?.timezone
    });
  });
  const groups = $derived(groupTopics(concepts, edges, panels?.projected_due_ids ?? []));
  const unlocks = $derived(unlocksNext(concepts, edges, panels?.projected_due_ids ?? []));
  const progress = $derived(progressByDay(panels?.history ?? []));
  const prompts = $derived(new Map((panels?.questions ?? []).map(q => [q.id, q.prompt])));
  const names = $derived(new Map(concepts.map((c) => [c.id, c.name] as const)));
  const nameOf = (id: string) => names.get(id) ?? id;
  const href = (id: string) => `/students/${encodeURIComponent(student)}?concept=${encodeURIComponent(id)}`;
  // Only a correct Keystone-graded answer advances the distinct-day gate, so only those
  // count as "already practised today" (a wrong or model-graded answer today does not).
  const practisedTodayIds = $derived.by(() => {
    const p = panels;
    if (!p || !snapshot) return new Set<string>();
    const today = localDay(p.at, p.timezone);
    return new Set(
      snapshot.answers.answers
        .filter(a => a.day === today && a.correct === true && a.grader === "keystone")
        .map(a => a.concept_id)
    );
  });
  const dueIds = $derived(new Set((panels?.due ?? []).map(d => d.concept_id)));
  const recheckNames = $derived(
    new Map((panels?.risk ?? []).map(r => [r.concept_id, r.slipped_prerequisites.map(s => s.name)] as const))
  );
  const warningIds = $derived(new Set((panels?.warnings ?? []).map(w => w.concept_id)));

  function rowNotes(row: TopicRow): string[] {
    const c = row.concept;
    const notes = topicNotes({
      status: c.status,
      checklist: checklists.get(c.id),
      missingNames: row.missingNames,
      missingDueNames: row.missingDueNames,
      missingMasterNames: row.missingMasterNames,
      practisedToday: practisedTodayIds.has(c.id),
      dueToday: dueIds.has(c.id),
      recheckNames: recheckNames.get(c.id) ?? [],
      timezone
    });
    if (c.status === "slipped" && warningIds.has(c.id) && c.dependents > 0) {
      notes.push(`${c.dependents} other ${c.dependents === 1 ? "topic" : "topics"} need this one first.`);
    }
    if (!notes.length && c.status === "not_started" && !row.missingNames.length) {
      notes.push("Ready when you are.");
    }
    return notes;
  }

  // The selected concept's checklist, from `why` when present (it is the same gates).
  const detailChecklist = $derived.by(() => {
    const g = panels?.why?.gates;
    if (!g || !detail) return undefined;
    return {
      concept_id: detail.concept.id,
      distinct_days: g.distinct_days,
      distinct_questions: g.distinct_questions,
      spread: g.spread,
      score: g.score,
      cooldown: g.cooldown
    };
  });
  const detailBlockers = $derived.by(() => {
    const chains = panels?.why?.blocking_chains ?? [];
    const roots = [...new Set(chains.map(ch => ch[ch.length - 1]).filter(Boolean))];
    return blockerSplit(
      roots.map(id => ({ id, name: nameOf(id) })),
      concepts,
      panels?.projected_due_ids ?? []
    );
  });
  const detailNotes = $derived.by(() => {
    if (!detail) return [];
    return topicNotes({
      status: detail.concept.status,
      checklist: detailChecklist,
      missingNames: detailBlockers.missingNames,
      missingDueNames: detailBlockers.missingDueNames,
      missingMasterNames: detailBlockers.missingMasterNames,
      practisedToday: practisedTodayIds.has(detail.concept.id),
      dueToday: dueIds.has(detail.concept.id),
      recheckNames: recheckNames.get(detail.concept.id) ?? [],
      timezone
    });
  });
</script>

<svelte:head>
  <title>{student} · Keystone</title>
</svelte:head>

<div class="heading">
  <h1>{student}</h1>
  <div class="heading-side">
    <p class="conn" role="status" data-connection={connection}>
      <span class="dot" aria-hidden="true"></span>
      {connection === "live" ? "Live" : connection}
    </p>
    <label class="dev-toggle">
      <input type="checkbox" bind:checked={devOn} />
      Show developer details
    </label>
  </div>
</div>

{#if failure && !snapshot}
  <p class="problem" role="alert" data-testid="failure">
    {failureText(failure, student)}
    <a href="/">Back to students</a>
  </p>
{:else if !snapshot}
  <p class="muted">Loading…</p>
{:else}
  {#if failure}
    <p class="problem" role="alert">Showing the last data we got. Latest refresh failed: {failure.message}</p>
  {/if}

  <section aria-labelledby="today-h" class="panel lead">
    <h2 id="today-h">Today</h2>
    <p class="today-sentence" data-testid="today-sentence">{todayPlan.sentence}</p>
    {#if todayPlan.items.length}
      <ul class="today-list">
        {#each todayPlan.items as item (item.id)}
          <li data-testid={`today-${item.id}`}>
            <a href={href(item.id)}>{item.name}</a> — {item.reason}
          </li>
        {/each}
      </ul>
    {/if}
    <p class="cta">{ASSISTANT_CTA}.</p>
    {#if devOn && panels}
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
    {/if}
  </section>

  <section aria-labelledby="topics-h" class="panel">
    <h2 id="topics-h">Your topics</h2>
    {#if concepts.length === 0}
      <p class="muted">No topics yet. Topics appear here when your assistant adds a chapter.</p>
    {:else}
      {#each groups as group (group.id)}
        <h3>{group.label}</h3>
        {#if !group.topics.length}
          <p class="muted">{group.empty}</p>
        {:else}
          <table>
            <thead>
              <tr><th scope="col">Topic</th><th scope="col">Progress</th><th scope="col">Next step</th></tr>
            </thead>
            <tbody>
              {#each group.topics as row (row.concept.id)}
                {@const c = row.concept}
                {@const checklistText = formatChecklist(checklists.get(c.id), c.status)}
                {@const notes = rowNotes(row)}
                <tr data-testid={`concept-${c.id}`} data-group={group.id}>
                  <th scope="row">
                    <a href={href(c.id)} aria-current={selected === c.id ? "true" : undefined}>{c.name}</a>
                  </th>
                  <td>
                    <StatusBadge status={c.status} />
                    {#if checklistText}<span class="check num">{checklistText}</span>{/if}
                  </td>
                  <td>{notes.length ? notes.join(" ") : "—"}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        {/if}
      {/each}
    {/if}
    {#if devOn && panels}
      <QueryReveal {panels} names={["list_concepts"]} note="These are the displayed concept rows; dependents is the stored transitive count." />
    {/if}
  </section>

  {#if detail}
    <section aria-labelledby="detail-h" class="panel">
      <h2 id="detail-h">{detail.concept.name}</h2>
      <p><StatusBadge status={detail.concept.status} /></p>
      <p>{detail.concept.description}</p>
      {#if formatChecklist(detailChecklist, detail.concept.status)}
        <p class="num">{formatChecklist(detailChecklist, detail.concept.status)}</p>
      {/if}
      {#if detailNotes.length}<p>{detailNotes.join(" ")}</p>{/if}
      <dl>
        <dt>Last correct answer</dt>
        <dd>{when(detail.concept.last_correct_at)}</dd>
        <dt>Mastered</dt>
        <dd>{when(detail.concept.mastered_at)}</dd>
        <dt>Check again after</dt>
        <dd class="num">{detail.concept.review_interval_days} days</dd>
        <dt>Questions</dt>
        <dd class="num">{detail.concept.questions}</dd>
      </dl>

      <h3>Needed first</h3>
      {#if detail.prerequisites.length === 0}
        <p class="muted">Nothing — this topic does not need anything first.</p>
      {:else}
        <ul class="chips">
          {#each detail.prerequisites as r (r.id)}
            <li><a href={href(r.id)}>{r.name ?? r.id}</a> <StatusBadge status={r.status} /></li>
          {/each}
        </ul>
      {/if}

      <h3>Needed later</h3>
      {#if detail.dependents.length === 0}
        <p class="muted">Nothing needs this topic yet. Topics that need it will appear here when they are added.</p>
      {:else}
        <ul class="chips">
          {#each detail.dependents as r (r.id)}
            <li><a href={href(r.id)}>{r.name ?? r.id}</a> <StatusBadge status={r.status} /></li>
          {/each}
        </ul>
      {/if}

      <h3>How it got here</h3>
      {#if detail.history.length === 0}
        <p class="muted">No changes yet. Changes appear here after answers move this topic between stages.</p>
      {:else}
        <ol class="history">
          {#each detail.history as h (h.id)}
            <li>
              <time datetime={h.at}>{when(h.at)}</time>:
              {statusLabel(h.from)} → {statusLabel(h.to)}.
            </li>
          {/each}
        </ol>
      {/if}
      {#if devOn && panels}
        <QueryReveal
          {panels}
          concept={detail.concept.id}
          frontier={[detail.concept.id]}
          names={["read_concept", "concept_history", "prerequisite_layer", "dependent_layer", "why", "questions_evidence", "mastery_subject_start", "mastery_timeline"]}
          note="The selected concept and its history come from direct reads. Repeat each layer query with newly reached, unvisited IDs and keep the first via per ID for shortest paths. Keystone calculates mastery gates and cooldown from evidence, history, subject start, and snapshot time. Blocking chains follow prerequisite links, and the latest status change comes from mastery_timeline."
        />
      {/if}
    </section>
  {/if}

  <section aria-labelledby="unlocks-h" class="panel">
    <h2 id="unlocks-h">What unlocks next</h2>
    {#if !unlocks.length}
      <p class="muted">Nothing is one step away yet. It fills in as soon as mastering a few topics would unlock another topic.</p>
    {:else}
      {#each unlocks.slice(0, 3) as group (group.missingNames.join("|"))}
        {@const parts = unlockParts(group.missingDueNames, group.missingMasterNames, group.targets)}
        <p>
          {parts.lead}{#each parts.unlockTargets as t, i (t.id)}{i > 0 ? ", " : " "}<a href={href(t.id)}>{t.name}</a>{/each}{#if parts.finishTargets.length}{parts.unlockTargets.length ? " and can finish" : ""}{#each parts.finishTargets as t, i (t.id)}{i > 0 ? ", " : " "}<a href={href(t.id)}>{t.name}</a>{/each}{/if}.
        </p>
      {/each}
    {/if}
  </section>

  <section class="panel" aria-labelledby="map-h">
    <h2 id="map-h">The map</h2>
    <ConceptGraph concepts={concepts} edges={edges} riskIds={panels?.risk_ids ?? []} {student} {selected} />
    {#if devOn && panels}
      <QueryReveal
        {panels}
        names={["list_concepts", "list_requires", ...(firstSlip ? ["load_bearing", "dependent_layer", "read_concept"] : [])]}
        concept={firstSlip?.id}
        frontier={firstSlip ? [firstSlip.id] : []}
        note={firstSlip
          ? "The first two reads supply the nodes and edges. The graph marks mastered concepts reached from slipped prerequisites. Start dependent_layer at the example slipped ID and repeat with each unvisited layer until empty. Use each slipped ID as a starting point to reproduce all risk markers."
          : "The first two reads supply the nodes and edges. Risk markers appear when a mastered concept depends on a slipped prerequisite."}
      />
      <QueryReveal
        label="Show worth-rechecking queries"
        {panels}
        concept={firstSlip?.id}
        frontier={firstSlip ? [firstSlip.id] : []}
        names={["list_concepts", "load_bearing", ...(firstSlip ? ["dependent_layer", "read_concept"] : [])]}
        note="Walk dependent_layer from each slipped concept with newly reached, unvisited IDs. Keystone groups mastered results and shortest paths, sorts by dependents then ID, and shows up to 20. The warnings come from load_bearing. read_concept supplies a missing slip timestamp."
      />
    {/if}
  </section>

  <section aria-labelledby="answers-h" class="panel answers">
    <h2 id="answers-h">
      History <span class="muted num" data-testid="answers-total">{snapshot.answers.total}</span>
    </h2>
    {#if snapshot.answers.total > snapshot.answers.answers.length}<p class="muted">Showing the latest {snapshot.answers.answers.length} of {snapshot.answers.total} answers.</p>{/if}
    {#if snapshot.answers.answers.length === 0}
      <p class="muted">No answers yet. Your answers will appear here after your first session with your assistant.</p>
    {:else}
      <table data-testid="answers">
        <thead>
          <tr>
            <th scope="col">When</th><th scope="col">Topic</th><th scope="col">Question</th><th scope="col">Your answer</th><th scope="col">Result</th>
          </tr>
        </thead>
        <tbody>
          {#each snapshot.answers.answers as a (a.id)}
            <tr data-testid={`answer-${a.id}`}>
              <td><time datetime={a.answered_at}>{when(a.answered_at)}</time></td>
              <td>{nameOf(a.concept_id)}</td>
              <td>{prompts.get(a.question_id) ?? a.question_id}</td>
              <td class="verbatim">{a.verbatim}</td>
              <td data-verdict={verdict(a.correct)}>{verdict(a.correct)}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    {/if}

    <h3>Progress by day</h3>
    {#if !progress.length}
      <p class="muted">No topics mastered or needed practice again yet. This fills in after a topic is mastered, or mastered and then needs practice again.{#if panels?.timezone} Days follow your study timezone ({panels.timezone}).{/if}</p>
    {:else}
      <table>
        <thead><tr><th scope="col">Day</th><th scope="col">Mastered</th><th scope="col">Needed practice again</th></tr></thead>
        <tbody>
          {#each progress as [day, counts]}
            <tr><th scope="row">{day}</th><td>{counts.mastered}</td><td>{counts.lost}</td></tr>
          {/each}
        </tbody>
      </table>
    {/if}
    {#if devOn && panels}
      <QueryReveal {panels} names={["list_answers", "list_questions", "list_concepts"]} note="list_answers is newest first. The panel shows the latest 100 answers and reports the full count. It joins question prompts and concept names by ID from the other reads." />
      <QueryReveal {panels} names={["mastery_timeline", "meta_read"]} note="Convert each change timestamp to the student's study timezone, then group by local day. Count transitions to mastered except from due as gains, and transitions from mastered or due to slipped as losses." />
    {/if}
  </section>
{/if}

<style>
  .heading {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 1rem;
    margin-bottom: 1rem;
    flex-wrap: wrap;
  }
  .heading-side {
    display: flex;
    flex-direction: column;
    align-items: flex-end;
    gap: 0.25rem;
  }
  .conn {
    margin: 0;
    color: var(--dim);
    display: inline-flex;
    align-items: center;
    gap: 0.4rem;
    font-size: 0.9rem;
  }
  .dev-toggle {
    color: var(--dim);
    font-size: 0.85rem;
    display: inline-flex;
    align-items: center;
    gap: 0.35rem;
    cursor: pointer;
  }
  .dev-toggle input {
    accent-color: var(--accent);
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
  .panel {
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: var(--radius-panel);
    padding: 1rem 1.1rem;
    min-width: 0;
    margin-bottom: 1rem;
  }
  .lead { margin-bottom: 1rem; }
  .today-sentence { font-size: 1.05rem; margin: 0 0 0.5rem; }
  .today-list { margin: 0 0 0.75rem; padding-left: 1.2rem; }
  .cta { margin: 0; color: var(--dim); }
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
  .check { display: block; color: var(--dim); font-size: 0.85rem; margin-top: 0.2rem; }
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
  @media (max-width: 30rem) {
    .heading-side { align-items: flex-start; }
  }
</style>
