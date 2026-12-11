<script lang="ts">
  import { onDestroy, onMount, untrack } from "svelte";
  import { page } from "$app/state";
  import { attach, reactive } from "@nrynss/chaaya/svelte";
  import { createLive, shouldPollNow, type Snapshot } from "./live";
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
    subjectStorageKey,
    topicNotes,
    unlockParts,
    unlocksNext,
    verdict,
    when,
    type TopicRow
  } from "./format";
  import { probeSessionFull } from "./session";
  import ConceptGraph from "./ConceptGraph.svelte";
  import StatusBadge from "./StatusBadge.svelte";
  import QueryReveal from "./QueryReveal.svelte";

  let { student }: { student: string } = $props();

  // Signed in as this student (#74), the heading (and title) carry the person's name —
  // the GitHub profile name, else the login, the address for an email account — never the
  // internal id, which appears only in URLs. While the probe is still out the heading is
  // empty rather than the id (which would flash, and be announced, before the name
  // replaces it). Once the probe has answered without a name — local mode, where there is
  // no sign-in — the heading is the student id the operator chose the page by.
  let displayName = $state<string | null>(null);
  let probeResolved = $state(false);
  let isOwnPublicDashboard = $state(false);
  onMount(() => {
    const controller = new AbortController();
    void probeSessionFull(controller.signal).then((s) => {
      if (controller.signal.aborted) return;
      probeResolved = true;
      if (s.kind === "in" && s.student === student) {
        displayName = s.name;
        isOwnPublicDashboard = true;
      }
    });
    return () => controller.abort();
  });
  const heading = $derived(displayName ?? (probeResolved ? student : ""));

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

  // The chosen subject (#59): "" is All subjects. Remembered per student in this browser,
  // like the developer toggle; a stored id the record no longer has falls back to All.
  let selectedSubjectId = $state(
    (() => {
      try {
        return typeof localStorage === "undefined"
          ? ""
          : (localStorage.getItem(subjectStorageKey(student)) ?? "");
      } catch {
        return "";
      }
    })()
  );
  $effect(() => {
    try {
      localStorage.setItem(subjectStorageKey(student), selectedSubjectId);
    } catch {
      // A browser that refuses storage simply does not remember the choice.
    }
  });

  let snapshot = $state.raw<Snapshot | null>(null);
  let failure = $state<{ code: string; message: string } | null>(null);

  const selected = $derived(page.url.searchParams.get("concept"));
  // The map's node style (#72): the compact pill everywhere, with `dot` reachable
  // as `?nodeStyle=dot` so the alternative can be screenshotted and compared.
  const mapNodeStyle = $derived(page.url.searchParams.get("nodeStyle") === "dot" ? "dot" : "pill");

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
  // Time alone can make a review due, without a write or an SSE event. A hidden tab does
  // not poll (#87): with several tabs open their minute ticks would otherwise land on the
  // server together. Becoming visible again refetches at once instead.
  const clockRefresh = setInterval(() => {
    if (shouldPollNow(document.visibilityState)) void live.refresh();
  }, 60_000);
  const onVisibilityChange = () => {
    if (shouldPollNow(document.visibilityState)) void live.refresh();
  };
  document.addEventListener("visibilitychange", onVisibilityChange);
  onDestroy(() => {
    clearInterval(clockRefresh);
    document.removeEventListener("visibilitychange", onVisibilityChange);
    live.dispose();
  });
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
  const subjects = $derived(panels?.subjects ?? []);
  const activeSubjectId = $derived(
    subjects.some((s) => s.id === selectedSubjectId) ? selectedSubjectId : ""
  );
  const scopedConcepts = $derived(
    activeSubjectId ? concepts.filter((c) => c.subject_id === activeSubjectId) : concepts
  );
  const scopedEdges = $derived.by(() => {
    if (!activeSubjectId) return edges;
    const ids = new Set(scopedConcepts.map((c) => c.id));
    return edges.filter((e) => ids.has(e.from) && ids.has(e.to));
  });
  const shownAnswers = $derived.by(() => {
    const all = snapshot?.answers.answers ?? [];
    if (!activeSubjectId) return all;
    const subjectOf = new Map(concepts.map((c) => [c.id, c.subject_id]));
    return all.filter((a) => subjectOf.get(a.concept_id) === activeSubjectId);
  });
  const todayPlan = $derived.by(() => {
    const p = panels;
    return buildToday({
      concepts: scopedConcepts,
      study: p?.study ?? [],
      due: p?.due ?? [],
      checklists: p?.checklists,
      answers: snapshot?.answers.answers ?? [],
      nowIso: p?.at ?? new Date().toISOString(),
      timezone: p?.timezone,
      subjectId: activeSubjectId || undefined
    });
  });
  const groups = $derived(
    groupTopics(scopedConcepts, scopedEdges, panels?.projected_due_ids ?? [], activeSubjectId || undefined)
  );
  const unlocks = $derived(
    unlocksNext(scopedConcepts, scopedEdges, panels?.projected_due_ids ?? [], activeSubjectId || undefined)
  );
  const progress = $derived.by(() => {
    const history = panels?.history ?? [];
    if (!activeSubjectId) return progressByDay(history);
    const ids = new Set(scopedConcepts.map((c) => c.id));
    return progressByDay(history.filter((h) => ids.has(h.concept_id)));
  });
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
  <title>{heading ? `${heading} · Keystone` : "Keystone"}</title>
</svelte:head>

<div class="heading">
  <h1>{heading}</h1>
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
    {failureText(failure, heading || student)}
    <a href="/">Back to the home page</a>
  </p>
{:else if !snapshot}
  <p class="muted">Loading…</p>
{:else}
  {#if failure}
    <p class="problem" role="alert">Showing the last data we got. Latest refresh failed: {failure.message}</p>
  {/if}

  {#if subjects.length}
    <div class="subject-switcher">
      <label for="subject-select">Subject</label>
      <select id="subject-select" data-testid="subject-switcher" bind:value={selectedSubjectId}>
        <option value="">All subjects</option>
        {#each subjects as s (s.id)}
          <option value={s.id}>{s.name}</option>
        {/each}
      </select>
    </div>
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
    {:else if scopedConcepts.length === 0}
      <p class="muted">No topics in this subject yet.</p>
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
    <!-- scopedConcepts is every concept in All-subjects mode (and only the chosen
         subject's otherwise); ConceptGraph groups an All-subjects map by subject. -->
    <ConceptGraph concepts={scopedConcepts} edges={scopedEdges} riskIds={panels?.risk_ids ?? []} {student} {selected} nodeStyle={mapNodeStyle} />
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
      History <span class="muted num" data-testid="answers-total">{activeSubjectId ? shownAnswers.length : snapshot.answers.total}</span>
    </h2>
    {#if !activeSubjectId && snapshot.answers.total > snapshot.answers.answers.length}<p class="muted">Showing the latest {snapshot.answers.answers.length} of {snapshot.answers.total} answers.</p>{/if}
    {#if shownAnswers.length === 0}
      <p class="muted">{#if activeSubjectId}No answers in this subject yet.{:else}No answers yet. Your answers will appear here after your first session with your assistant.{/if}</p>
    {:else}
      <table data-testid="answers">
        <thead>
          <tr>
            <th scope="col">When</th><th scope="col">Topic</th><th scope="col">Question</th><th scope="col">Your answer</th><th scope="col">Result</th>
          </tr>
        </thead>
        <tbody>
          {#each shownAnswers as a (a.id)}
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

{#if isOwnPublicDashboard}
  <section class="panel" aria-labelledby="account-h">
    <h2 id="account-h">Account</h2>
    <a href="/auth/account/delete" data-sveltekit-reload>Delete my account</a>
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
  .subject-switcher {
    display: flex;
    align-items: center;
    gap: 0.5rem;
    margin-bottom: 1rem;
    color: var(--dim);
    font-size: 0.9rem;
  }
  .subject-switcher select {
    font: inherit;
    color: var(--text);
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: var(--radius-panel);
    padding: 0.25rem 0.5rem;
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
