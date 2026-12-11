<script lang="ts">
  import { onMount } from "svelte";
  import { students } from "#lib/client.ts";
  import Landing from "#lib/Landing.svelte";
  import { probeSession } from "#lib/session.ts";

  // `/` signed out on the hosted server is the landing page (#46); signed in, and in local
  // mode, it is exactly the student list it was before. probeSession tells the three apart
  // from /auth/me (401 = public and signed out; anything else keeps today's behaviour).
  let mode = $state<"loading" | "landing" | "list">("loading");
  let list = $state<string[] | null>(null);
  let failure = $state<string | null>(null);

  onMount(() => {
    const controller = new AbortController();
    void (async () => {
      const session = await probeSession(controller.signal);
      if (controller.signal.aborted) return;
      if (session === "out") {
        mode = "landing";
        return;
      }
      mode = "list";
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

<svelte:head>
  <title>{mode === "landing" ? "Keystone — your study guide, inside the AI you already use" : "Keystone"}</title>
</svelte:head>

{#if mode === "loading"}
  <p class="muted">Loading…</p>
{:else if mode === "landing"}
  <Landing />
{:else}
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
