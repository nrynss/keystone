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
  {#if theme.mode === "system"}<span aria-hidden="true">◐</span>{:else if theme.mode === "light"}<span aria-hidden="true">☀</span>{:else}<span aria-hidden="true">☾</span>{/if}
</button>
<style>
  button { display:grid; place-items:center; width:2rem; height:2rem; padding:0; border:1px solid var(--line); border-radius:var(--radius-control); background:var(--surface); color:var(--text); cursor:pointer; font-size:1.15rem; }
</style>
