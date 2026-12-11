<script lang="ts">
  import { reactive } from "@nrynss/chaaya/svelte";
  import { theme as themeStore, type ThemeMode } from "@nrynss/chaaya/theme";
  const theme = reactive(themeStore);
  function next() {
    const system = window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
    const opposite = system === "dark" ? "light" : "dark";
    const nextMode: ThemeMode = theme.mode === "system" ? opposite : theme.mode === opposite ? system : "system";
    theme.set(nextMode);
  }
</script>
<button type="button" onclick={next} aria-label={`Theme: ${theme.mode}. Change theme`} title={`Theme: ${theme.mode}. Click to cycle system, light and dark.`}>
  <!-- Inline SVG in currentColor: text glyphs (◐ ☀ ☾) fell back to colour-emoji fonts that
       ignore the theme colour and nearly vanished on the dark header. -->
  <svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
    {#if theme.mode === "system"}
      <circle cx="12" cy="12" r="8.5" /><path d="M12 3.5a8.5 8.5 0 0 1 0 17z" fill="currentColor" />
    {:else if theme.mode === "light"}
      <circle cx="12" cy="12" r="4" /><path d="M12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4" />
    {:else}
      <path d="M20.5 14.5A8.5 8.5 0 1 1 9.5 3.5a7 7 0 0 0 11 11z" />
    {/if}
  </svg>
</button>
<style>
  button { display:grid; place-items:center; width:2rem; height:2rem; padding:0; border:1px solid var(--line); border-radius:var(--radius-control); background:var(--surface); color:var(--text); cursor:pointer; font-size:1.15rem; }
</style>
