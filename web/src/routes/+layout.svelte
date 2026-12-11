<script lang="ts">
  import "../app.css";
  import { onMount } from "svelte";
  import { page } from "$app/state";
  import ThemeSwitch from "#lib/ThemeSwitch.svelte";
  import { probeSessionFull, type SessionProbe, REPO_URL, RELATE_URL, HACKATHON_URL, LICENSE_URL } from "#lib/session.ts";

  let { children } = $props();

  // A single trailing slash is the same page (the server allows /help/ and /privacy/ too).
  const pathname = $derived(
    page.url.pathname.length > 1 && page.url.pathname.endsWith("/")
      ? page.url.pathname.slice(0, -1)
      : page.url.pathname
  );
  const isPublicPage = $derived(["/", "/help", "/privacy", "/relate"].includes(pathname));

  // Public pages get the full header and footer; every page gets a Help link. Signed out
  // (public mode), the header offers Sign in; signed in, it shows the person's name and a
  // "My dashboard" link to their own page (#74) — the internal id appears in the link's
  // href only, never as text. Until the probe answers, neither shows (the same rendering
  // as local mode, so nothing flashes).
  let probe = $state<SessionProbe | null>(null);
  onMount(() => {
    const controller = new AbortController();
    void probeSessionFull(controller.signal).then((s) => {
      if (!controller.signal.aborted) probe = s;
    });
    return () => controller.abort();
  });

  let version = $state<string | null>(null);
  onMount(() => {
    const controller = new AbortController();
    void fetch("/healthz", { signal: controller.signal })
      .then(async (r) => {
        if (!r.ok) return null;
        const body: unknown = await r.json().catch(() => null);
        if (typeof body === "object" && body !== null && "version" in body) {
          const v = String((body as { version: unknown }).version);
          const commit = "commit" in body ? String((body as { commit: unknown }).commit) : "";
          return commit && commit !== "unknown" ? `${v} (${commit.slice(0, 7)})` : v;
        }
        return null;
      })
      .then((v) => {
        if (!controller.signal.aborted) version = v;
      })
      .catch(() => {});
    return () => controller.abort();
  });
</script>

<a class="skip-link" href="#main">Skip to content</a>
<header class="top">
  <a class="brand" href="/">
    <svg viewBox="0 0 24 24" width="22" height="22" aria-hidden="true" focusable="false">
      <path d="M3 21V12a9 9 0 0 1 18 0v9h-5v-8.5a4 4 0 0 0-8 0V21z" fill="currentColor" />
    </svg>
    Keystone
  </a>
  {#if isPublicPage}
    <nav class="center-nav" aria-label="Sections">
      <a href="/#how-it-works">How it works</a>
      <a href="/#connect">Connect</a>
      <a href="/help">Help</a>
      <a href={REPO_URL}>GitHub</a>
    </nav>
    <details class="mobile-nav">
      <summary aria-label="Sections menu">Menu</summary>
      <nav aria-label="Sections">
        <a href="/#how-it-works">How it works</a>
        <a href="/#connect">Connect</a>
        <a href="/help">Help</a>
        <a href={REPO_URL}>GitHub</a>
      </nav>
    </details>
  {/if}
  <span class="spacer"></span>
  {#if !isPublicPage}
    <a class="help-link" href="/help">Help</a>
  {/if}
  <ThemeSwitch />
  {#if probe?.kind === "out"}
    <a class="sign-in" href="/auth/login">Sign in</a>
  {:else if probe?.kind === "in" && probe.student}
    {#if probe.name}
      <span class="who">{probe.name}</span>
    {/if}
    <a class="sign-in" href={`/students/${encodeURIComponent(probe.student)}`}>My dashboard</a>
  {/if}
</header>

<main id="main" tabindex="-1">
  {@render children()}
</main>

{#if isPublicPage}
  <footer class="foot">
    <nav aria-label="Footer">
      <a href={REPO_URL}>Repository</a>
      <a href={RELATE_URL}>Relate</a>
      <a href={HACKATHON_URL}>Hackathon entry</a>
      <a href="/privacy">Privacy</a>
      <a href="/relate">Built on Relate</a>
      <a href="/help">Help</a>
      <a href="/healthz">/healthz</a>
      <a href={LICENSE_URL}>Apache-2.0 licence</a>
    </nav>
    <p>
      Built on Relate, an embedded graph database.
      {#if version}
        <span class="num">Version {version}</span>
      {/if}
    </p>
  </footer>
{/if}

<style>
  .skip-link {
    position: absolute;
    left: 0.5rem;
    top: -3rem;
    z-index: 10;
    padding: 0.5rem 1rem;
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: var(--radius-control);
    color: var(--text);
    transition: top 0.15s ease;
  }
  .skip-link:focus-visible {
    top: 0.5rem;
  }
  @media (prefers-reduced-motion: reduce) {
    .skip-link {
      transition: none;
    }
  }
  .top {
    display: flex;
    align-items: center;
    gap: 1rem;
    padding: 0.75rem 1.25rem;
    background: var(--surface);
    border-bottom: 1px solid var(--line);
    flex-wrap: wrap;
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
  .center-nav {
    display: none;
    gap: 1.25rem;
  }
  @media (min-width: 768px) {
    .center-nav {
      display: flex;
    }
    .mobile-nav {
      display: none;
    }
  }
  .center-nav a,
  .mobile-nav nav a,
  .help-link {
    color: var(--text);
    text-decoration: none;
    font-weight: 550;
  }
  .center-nav a:hover,
  .mobile-nav nav a:hover,
  .help-link:hover {
    text-decoration: underline;
  }
  .mobile-nav {
    position: relative;
  }
  .mobile-nav summary {
    cursor: pointer;
    font-weight: 600;
    list-style: none;
  }
  .mobile-nav nav {
    position: absolute;
    top: calc(100% + 0.5rem);
    left: 0;
    z-index: 10;
    display: grid;
    gap: 0.4rem;
    padding: 0.75rem 1rem;
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: var(--radius-panel);
    min-width: 10rem;
  }
  .spacer {
    flex: 1;
  }
  .who {
    font-weight: 600;
    color: var(--text);
    overflow-wrap: anywhere;
  }
  .sign-in {
    padding: 0.45rem 1rem;
    border: 1px solid var(--accent);
    border-radius: var(--radius-control);
    background: var(--accent);
    color: var(--on-accent);
    text-decoration: none;
    font-weight: 600;
  }
  main {
    max-width: 72rem;
    margin: 0 auto;
    padding: 1.25rem;
  }
  main:focus {
    outline: none;
  }
  .foot {
    max-width: 72rem;
    margin: 0 auto;
    padding: 1.5rem 1.25rem 2.5rem;
    border-top: 1px solid var(--line);
    color: var(--dim);
    font-size: 0.9rem;
  }
  .foot nav {
    display: flex;
    gap: 1.25rem;
    flex-wrap: wrap;
    margin-bottom: 0.5rem;
  }
  .foot nav a {
    color: var(--text);
    font-weight: 550;
  }
  .foot p {
    margin: 0;
  }
</style>
