<script lang="ts">
  import { reactive } from "@nrynss/chaaya/svelte";
  import { theme as themeStore, type ThemeMode } from "@nrynss/chaaya/theme";

  const theme = reactive(themeStore);
  const modes: readonly ThemeMode[] = ["system", "light", "dark"];
</script>

<div class="switch" role="group" aria-label="Theme">
  {#each modes as mode (mode)}
    <button type="button" aria-pressed={theme.mode === mode} onclick={() => theme.set(mode)}>
      {mode}
    </button>
  {/each}
</div>

<style>
  .switch {
    display: inline-flex;
    border: 1px solid var(--line);
    border-radius: var(--radius-control);
    overflow: hidden;
  }
  button {
    background: var(--surface);
    border: 0;
    padding: 0.25rem 0.7rem;
    cursor: pointer;
    color: var(--dim);
  }
  button + button {
    border-left: 1px solid var(--line);
  }
  button[aria-pressed="true"] {
    background: var(--accent);
    color: var(--on-accent);
  }
</style>
