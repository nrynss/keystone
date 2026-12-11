<script lang="ts">
  import "../app.css";
  import { onMount } from "svelte";
  import { page } from "$app/state";
  import ThemeSwitch from "#lib/ThemeSwitch.svelte";
  import { probeSessionFull, type SessionProbe, REPO_URL, RELATE_URL, HACKATHON_URL, LICENSE_URL } from "#lib/session.ts";

  let { children } = $props();
  let menuOpen = $state(false);
  let menuButton: HTMLButtonElement;
  function menuKeydown(event: KeyboardEvent) {
    if (event.key === "Escape" && menuOpen) { menuOpen = false; menuButton?.focus(); }
  }
  function navClick(event: MouseEvent) {
    menuOpen = false;
    const url = new URL((event.currentTarget as HTMLAnchorElement).href);
    if (url.pathname === pathname && url.hash) {
      const target = document.querySelector<HTMLElement>(url.hash);
      if (target) { target.tabIndex = -1; target.focus({ preventScroll: true }); }
    }
  }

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

<svelte:window onkeydown={menuKeydown} />
<a class="skip-link" href="#main">Skip to content</a>
<header class="top">
  <a class="brand" href="/">
    <svg viewBox="0 0 24 24" width="22" height="22" aria-hidden="true" focusable="false">
      <path d="M3 21V12a9 9 0 0 1 18 0v9h-5v-8.5a4 4 0 0 0-8 0V21z" fill="currentColor" />
    </svg>
    Keystone
  </a>
  <div class="mobile-nav">
    <button bind:this={menuButton} type="button" aria-label="Sections menu" aria-expanded={menuOpen} onclick={() => menuOpen = !menuOpen}>Menu</button>
    <nav aria-label="Sections" class:open={menuOpen}>
      <a onclick={navClick} aria-current={pathname === "/" && page.url.hash === "#how-it-works" ? "location" : undefined} href="/#how-it-works">How it works</a>
      <a onclick={navClick} aria-current={pathname === "/" && page.url.hash === "#connect" ? "location" : undefined} href="/#connect">Connect</a>
      <a onclick={navClick} href="/relate" aria-current={pathname === "/relate" ? "page" : undefined}>Built on Relate</a>
      <a onclick={navClick} href="/help" aria-current={pathname === "/help" ? "page" : undefined}>Help</a>
      <a onclick={navClick} href="/privacy" aria-current={pathname === "/privacy" ? "page" : undefined}>Privacy</a>
      <a onclick={navClick} href={REPO_URL}>GitHub</a>
    </nav>
  </div>
  <span class="spacer"></span>
  <ThemeSwitch />
  {#if probe?.kind === "out"}
    <a class="sign-in" href="/auth/login">Sign in</a>
  {:else if probe?.kind === "in" && probe.student}
    {#if probe.name}
      <span class="who">{probe.name}</span>
    {/if}
    <a class="sign-in" href={`/students/${encodeURIComponent(probe.student)}`} aria-current={pathname === `/students/${encodeURIComponent(probe.student)}` ? "page" : undefined}>My dashboard</a>
  {/if}
</header>

<main id="main" tabindex="-1" class:public-page={isPublicPage}>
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

  .mobile-nav nav a {
    color: var(--text);
    text-decoration: none;
    font-weight: 550;
  }
  .mobile-nav nav a:hover {
    text-decoration: underline;
  }
  .mobile-nav {
    position: relative;
  }
  .mobile-nav button {
    cursor: pointer;
    font-weight: 600;
    border: 0; background: transparent; color: var(--text); padding: .4rem;
  }
  .mobile-nav nav {
    position: absolute;
    top: calc(100% + 0.5rem);
    left: 0;
    z-index: 10;
    display: none;
    gap: 0.4rem;
    padding: 0.75rem 1rem;
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: var(--radius-panel);
    min-width: 10rem;
  }
  .mobile-nav nav.open { display: grid; }
  @media (min-width: 1024px) {
    .mobile-nav { display: contents; }
    .mobile-nav button { display: none; }
    .mobile-nav nav, .mobile-nav nav.open { position: static; display: flex; gap: 1.25rem; padding: 0; border: 0; background: transparent; min-width: 0; }
  }
  .mobile-nav a[aria-current] { color: var(--accent); text-decoration: underline; text-underline-offset: .3em; }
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
  @media (max-width: 1023px) { .top { gap: .4rem; padding: .6rem .75rem; } .sign-in { padding: .4rem .65rem; } }
  main {
    max-width: var(--page-width);
    margin: 0 auto;
    padding: 1.25rem;
  }
  main:focus {
    outline: none;
  }
  .foot {
    max-width: var(--page-width);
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
