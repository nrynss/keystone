<script lang="ts">
  import { onMount } from "svelte";
  import Landing from "#lib/Landing.svelte";
  import StudentList from "#lib/StudentList.svelte";
  import { probeSessionFull, type SessionProbe } from "#lib/session.ts";

  // `/` is the landing page for everyone on the hosted server, signed in or out (#74);
  // in local mode it stays exactly the student chooser it was. Until the probe answers,
  // neither shows, so a signed-in visitor never sees a flash of the list.
  let probe = $state<SessionProbe | null>(null);

  onMount(() => {
    const controller = new AbortController();
    void probeSessionFull(controller.signal).then((s) => {
      if (!controller.signal.aborted) probe = s;
    });
    return () => controller.abort();
  });

  const landing = $derived(probe?.kind === "out" || probe?.kind === "in");
</script>

<svelte:head>
  <title>{landing ? "Keystone — your study guide, inside the AI you already use" : "Keystone"}</title>
</svelte:head>

{#if probe === null}
  <p class="muted">Loading…</p>
{:else if landing}
  <Landing student={probe.student} name={probe.name} />
{:else}
  <StudentList />
{/if}

<style>
  .muted {
    color: var(--dim);
  }
</style>
