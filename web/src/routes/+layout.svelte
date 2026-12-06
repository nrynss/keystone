<script lang="ts">
  import "../app.css";
  import ThemeSwitch from "#lib/ThemeSwitch.svelte";

  let { children } = $props();
</script>

<header class="top">
  <a class="brand" href="/">
    <svg viewBox="0 0 24 24" width="22" height="22" aria-hidden="true" focusable="false">
      <path d="M3 21V12a9 9 0 0 1 18 0v9h-5v-8.5a4 4 0 0 0-8 0V21z" fill="currentColor" />
    </svg>
    Keystone
  </a>
  <ThemeSwitch />
</header>

<main>
  {@render children()}
</main>

<style>
  .top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 0.75rem 1.25rem;
    background: var(--surface);
    border-bottom: 1px solid var(--line);
  }
  .brand {
    display: inline-flex;
    align-items: center;
    gap: 0.5rem;
    color: var(--text);
    font-weight: 650;
    letter-spacing: 0.02em;
    text-decoration: none;
  }
  .brand svg {
    color: var(--accent);
  }
  main {
    max-width: 72rem;
    margin: 0 auto;
    padding: 1.25rem;
  }
</style>
