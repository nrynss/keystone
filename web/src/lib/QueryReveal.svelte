<script lang="ts">
  import type { Panels } from "./types";
  let { panels, names, note, concept = null, frontier = [], label = "Show the query" }: {
    panels: Panels; names: string[]; note: string; concept?: string | null; frontier?: string[]; label?: string;
  } = $props();
  const quote = (s: string) => `'${s.replaceAll("'", "'\\''")}'`;
  function command(name: string): string {
    const params: Record<string, unknown> = {};
    if (name === "due_for_review") params.now = panels.at;
    if (name === "next_to_study_projected") params.due = panels.projected_due_ids;
    // #59: the subject-filtered reads take $subject_id; null is every subject (the panel's view).
    if (["due_for_review", "next_to_study", "next_to_study_projected", "mastery_subject_start"].includes(name))
      params.subject_id = null;
    if (["read_concept", "concept_history", "why"].includes(name)) params.id = concept ?? "";
    if (name === "questions_evidence") params.concept_id = concept ?? "";
    if (["prerequisite_layer", "dependent_layer"].includes(name)) params.frontier = frontier;
    const args = Object.entries(params).map(([k, v]) => ` --param ${quote(`${k}=${JSON.stringify(v)}`)}`).join("");
    return `relate --database samples/algebra.rl --read-only --max-rows 0${args} -c ${quote(panels.queries[name] ?? "")}`;
  }
</script>
<details class="query-reveal">
  <summary>{label}</summary>
  <p>
    Snapshot at <time datetime={panels.at}>{panels.at}</time>. To inspect another guide,
    replace <code>samples/algebra.rl</code> with the path to its snapshot.
    If a writer holds the file, close it first.
  </p>
  <p>{note}</p>
  {#each names as name}
    <h4>{name}</h4>
    <pre><code>{command(name)}</code></pre>
  {/each}
</details>
<style>
  .query-reveal { margin-top: 1rem; font-size: .875rem; }
  summary { cursor: pointer; color: var(--dim); }
  h4 { margin: .8rem 0 .3rem; }
  pre { max-width: 100%; overflow: auto; padding: .6rem; white-space: pre; border: 1px solid var(--line); }
</style>
