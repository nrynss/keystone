<script lang="ts">
  import { onMount } from "svelte";
  import StudentList from "#lib/StudentList.svelte";
  import NotFound from "#lib/NotFound.svelte";
  import { probeSessionFull, type SessionProbe } from "#lib/session.ts";

  // The operator's all-students list (#74). Nothing links here, and at the HTTP layer this
  // path is indistinguishable from any unknown route: signed out the server answers the
  // plain JSON 404, signed in it serves the SPA shell to everyone alike. The page itself
  // decides from `/auth/me`: the operator (whose answer alone carries `operator: true`)
  // sees the list; anyone else sees the same generic not-found view as an unknown route.
  // In local mode there is no sign-in, so the probe reads "local" and the chooser shows,
  // exactly as at `/`. Until the probe answers, neither shows (no list flash, no 404 flash).
  let probe = $state<SessionProbe | null>(null);

  onMount(() => {
    const controller = new AbortController();
    void probeSessionFull(controller.signal).then((s) => {
      if (!controller.signal.aborted) probe = s;
    });
    return () => controller.abort();
  });

  const showList = $derived(
    probe !== null && (probe.kind === "local" || probe.operator)
  );
</script>

<svelte:head>
  {#if showList}
    <title>Students · Keystone</title>
  {/if}
</svelte:head>

{#if probe === null}
  <p class="muted">Loading…</p>
{:else if showList}
  <StudentList />
{:else}
  <NotFound />
{/if}

<style>
  .muted {
    color: var(--dim);
  }
</style>
