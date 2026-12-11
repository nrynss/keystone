<script lang="ts">
  import { onMount } from "svelte";
  import { students } from "#lib/client.ts";

  // The all-students chooser: `/` in local mode, and `/operator` in public mode for the
  // operator alone (#74). The server decides who sees what: `/api/students` lists everyone
  // locally and to the operator, and only the viewer otherwise.
  let list = $state<string[] | null>(null);
  let failure = $state<string | null>(null);

  onMount(() => {
    const controller = new AbortController();
    void (async () => {
      try {
        const r = await students(controller.signal);
        if (!controller.signal.aborted) list = r.students;
      } catch (e: unknown) {
        if (!controller.signal.aborted) failure = e instanceof Error ? e.message : String(e);
      }
    })();
    return () => controller.abort();
  });
</script>

<h1>Students</h1>

{#if failure}
  <p class="problem" role="alert">Could not load students: {failure}</p>
{:else if list === null}
  <p class="muted">Loading…</p>
{:else if list.length === 0}
  <p class="muted">No students yet. A student appears here once they have a store in the data directory.</p>
{:else}
  <ul class="students">
    {#each list as id (id)}
      <li><a href={`/students/${encodeURIComponent(id)}`}>{id}</a></li>
    {/each}
  </ul>
{/if}

<style>
  h1 {
    margin-bottom: 1rem;
  }
  .students {
    list-style: none;
    padding: 0;
    margin: 0;
    display: grid;
    gap: 0.5rem;
  }
  .students a {
    display: block;
    padding: 0.7rem 1rem;
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: var(--radius-panel);
    text-decoration: none;
    font-weight: 550;
  }
  .muted {
    color: var(--dim);
  }
  .problem {
    color: var(--stop);
  }
</style>
