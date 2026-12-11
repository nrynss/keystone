<script lang="ts">
  import ConceptGraph from "./ConceptGraph.svelte";
  import { CLIENTS, type ClientStatus } from "./clients";
  import { onMount } from "svelte";
  import {
    DEFAULT_AUTH_CONFIG,
    probeConfig,
    type AuthConfig
  } from "./session";
  import type { ConceptSummary, Edge } from "./types";

  // Signed in (#74): `/`'s probe passes who this is, so the dashboard buttons go to their
  // own page instead of asking them to sign in again. Signed out: unchanged.
  let { student = null, name = null }: { student?: string | null; name?: string | null } = $props();
  const dashboardHref = $derived(student ? `/students/${encodeURIComponent(student)}` : "/auth/login");
  const dashboardLabel = $derived(student ? "My dashboard" : "Sign in to your dashboard");

  // Which sign-in methods this server actually has (`/auth/config`): the words below claim
  // email sign-in only when it is on (#74). Until the probe answers (or if it fails), email
  // stays unclaimed.
  let config = $state<AuthConfig>(DEFAULT_AUTH_CONFIG);
  onMount(() => {
    const controller = new AbortController();
    void probeConfig(controller.signal).then((c) => {
      if (!controller.signal.aborted) config = c;
    });
    return () => controller.abort();
  });

  // The hero map: four topics from the committed sample guide (samples/algebra.rl),
  // with their real statuses, dependent counts and edges (verified against the file:
  // percentages is id `percent` and requires both decimals and ratios).
  const heroConcepts: ConceptSummary[] = [
    { id: "fractions", name: "Fractions", status: "mastered", dependents: 9 },
    { id: "ratios", name: "Ratios", status: "mastered", dependents: 5 },
    { id: "percent", name: "Percentages", status: "mastered", dependents: 1 },
    { id: "decimals", name: "Decimals", status: "mastered", dependents: 2 }
  ];
  const heroEdges: Edge[] = [
    { from: "ratios", to: "fractions" },
    { from: "decimals", to: "fractions" },
    { from: "percent", to: "decimals" },
    { from: "percent", to: "ratios" }
  ];

  // Same lesson ("Binary") in three clients. Clips play only when motion is allowed; the
  // still (the clip's poster) shows otherwise and before the page hydrates.
  const demos = [
    { id: "claude", clip: "demo-claude-binary", still: "demo-claude-quiz-bits", caption: "Claude builds the topics and quizzes you", alt: "Claude quizzing on the Bits topic of a Binary lesson" },
    { id: "chatgpt", clip: "demo-chatgpt-binary", still: "demo-chatgpt-same-record", caption: "ChatGPT picks up the same record", alt: "ChatGPT reading the same Binary record and drawing its prerequisites" },
    { id: "grok", clip: "demo-grok-binary", still: "demo-grok-why-held-back", caption: "Grok explains what is held back", alt: "Grok explaining why a Binary topic is held back" }
  ];
  let motionOk = $state(false);
  onMount(() => {
    const query = window.matchMedia("(prefers-reduced-motion: reduce)");
    const update = () => (motionOk = !query.matches);
    update();
    query.addEventListener("change", update);
    return () => query.removeEventListener("change", update);
  });

  const pillLabel: Record<ClientStatus, string> = {
    verified: "Verified",
    connected: "Connected",
    untested: "Untested",
    parked: "Not available yet",
    local: "Local"
  };
</script>

<section class="hero" aria-labelledby="top-h">
  <div>
    <p class="eyebrow">A study guide that grows with you</p>
    <h1 id="top-h">Your study guide, inside the AI you already use.</h1>
    <p class="lede">Turn a chapter into a topic map, practise what matters, and know what to study next.</p>
    <div class="actions"><a class="btn primary" href="#connect">Connect to your AI</a><a class="btn" href={dashboardHref}>{dashboardLabel}</a></div>
    <p class="small">Open your assistant and say <strong>“Keystone review.”</strong></p>
  </div>
  <div class="visual hero-graph"><ConceptGraph concepts={heroConcepts} edges={heroEdges} riskIds={[]} student="ann" selected={null} interactive={false} compact /><p class="small">A slice of the sample guide: topics and their prerequisites.</p></div>
</section>
<section id="how-it-works">
  <p class="eyebrow">From reading to understanding</p><h2>How it works</h2>
  <div class="steps"><article><span aria-hidden="true">📄</span><h3>Paste a chapter</h3><p>Share notes, a chapter or a syllabus with your assistant.</p></article><article><span aria-hidden="true">⌘</span><h3>Build your topic map</h3><p>Keystone records topics and what each needs first.</p></article><article><span aria-hidden="true">✓</span><h3>Practise and progress</h3><p>Answer questions and see what to study next, with a reason.</p></article></div>
  <p><a href="/help#session">See a study session step by step →</a></p>
</section>
<section id="connect"><p class="eyebrow">Meet your assistant</p><h2>Works with your AI</h2>
  <p>Connect over MCP and sign in {#if config.github && config.email}with GitHub or an emailed code{:else if config.github}with GitHub{:else if config.email}with an emailed code{:else}at the sign-in page{/if}.</p>
  <div class="clients">{#each CLIENTS as client (client.id)}<a href="/help#client-guides"><strong>{client.name}</strong><span>{pillLabel[client.status]}</span></a>{/each}</div>
  <p><a href="/help#client-guides">Read the connect guide →</a></p>
</section>
<section id="demo" aria-labelledby="demo-h"><p class="eyebrow">One record, any assistant</p><h2 id="demo-h">The same lesson in every client</h2>
  <!-- A link, not an embedded player: an iframe would need a frame-src for YouTube in the CSP and
       would send every visitor's request there. The poster is our own image. -->
  <a class="video" href="https://www.youtube.com/watch?v=QgnVWNNPsdo"><picture><source srcset="/media/demo-video-poster.avif" type="image/avif" /><img src="/media/demo-video-poster.webp" alt="" width="1280" height="720" loading="lazy" /></picture><span class="video-label"><span class="play" aria-hidden="true"><svg viewBox="0 0 24 24" width="16" height="16"><path d="M8 5v14l11-7z" fill="currentColor"/></svg></span>Watch the 2-minute demo on YouTube</span></a>
  <div class="demos">{#each demos as d (d.id)}<figure>{#if motionOk}<video src="/media/{d.clip}.mp4" poster="/media/{d.still}.webp" aria-label={d.alt} autoplay loop muted playsinline preload="metadata"></video>{:else}<picture><source srcset="/media/{d.still}.avif" type="image/avif" /><img src="/media/{d.still}.webp" alt={d.alt} width="640" height="400" loading="lazy" /></picture>{/if}<figcaption>{d.caption}</figcaption></figure>{/each}</div>
  <figure class="history"><picture><source srcset="/media/demo-dashboard-map-history.avif" type="image/avif" /><img src="/media/demo-dashboard-map-history.webp" alt="Dashboard map and history table listing answers given through Claude and Grok" width="1206" height="637" loading="lazy" /></picture><figcaption>Answers from every client land in one history.</figcaption></figure>
</section>
<section id="dashboard" class="feature"><div><p class="eyebrow">Your progress at a glance</p><h2>The dashboard</h2><p>See what is ready, what needs practice, and the topics each step unlocks.</p><a class="btn" href={dashboardHref}>{dashboardLabel}</a></div><div class="preview"><img class="preview-light" src="/media/dashboard-preview.png" alt="Example dashboard showing a topic map and study progress" loading="lazy" /><img class="preview-dark" src="/media/dashboard-preview-dark.png" alt="Example dashboard showing a topic map and study progress" loading="lazy" /></div></section>
<section class="feature"><div><p class="eyebrow">A graph beneath the guide</p><h2>Built on Relate</h2><p>One embedded graph keeps topics, questions and answers together, making the connections behind your next step visible.</p><a href="/relate">Explore how it works →</a></div><div class="visual"><ConceptGraph concepts={heroConcepts} edges={heroEdges} riskIds={[]} student="ann" selected={null} interactive={false} compact /></div></section>
<section class="privacy"><p>Your study record belongs to you. <a href="/privacy">Read how Keystone handles your data →</a></p></section>
<style>
  section { margin: var(--section-space) 0; }
  .hero,.feature { display:grid; grid-template-columns: repeat(2,minmax(0,1fr)); align-items:center; gap:clamp(2rem,5vw,5rem); }
  .hero { margin-top: 2rem; min-height: 25rem; }
  h1 { font-size:clamp(2.4rem,4.6vw,4.6rem); line-height:1.05; letter-spacing:-.04em; max-width:15ch; }
  h2 { font-size:clamp(1.8rem,3vw,2.7rem); letter-spacing:-.025em; }
  h3 { font-size:1.15rem; margin:.7rem 0; }
  p { line-height:1.65; max-width:var(--prose-width); }
  .lede { font-size:1.2rem; }
  .eyebrow { color:var(--accent); font-weight:700; font-size:.85rem; text-transform:uppercase; letter-spacing:.08em; }
  .small { font-size:.9rem; color:var(--dim); }
  .actions { display:flex; flex-wrap:wrap; gap:.75rem; margin:1.5rem 0; }
  .visual, .steps article, .clients a { border:1px solid var(--line); border-radius:var(--radius-panel); background:var(--surface); padding:1.5rem; min-width:0; }
  .steps { display:grid; grid-template-columns:repeat(3,minmax(0,1fr)); gap:1rem; margin-top:1.5rem; }
  .steps span { color:var(--accent); font-weight:700; }
  .clients { display:flex; flex-wrap:wrap; gap:.75rem; }
  .clients a { display:flex; gap:1rem; padding:.75rem 1rem; text-decoration:none; color:var(--text); }
  .clients span { color:var(--dim); font-size:.85rem; }
  img { width:100%; height:auto; border:1px solid var(--line); border-radius:var(--radius-panel); }
  .preview-dark { display:none; }
  :global(html[data-theme="dark"]) .preview-light { display:none; }
  :global(html[data-theme="dark"]) .preview-dark { display:block; }
  @media (prefers-color-scheme: dark) { :global(html:not([data-theme="light"])) .preview-light { display:none; } :global(html:not([data-theme="light"])) .preview-dark { display:block; } }
  .demos { display:grid; grid-template-columns:repeat(3,minmax(0,1fr)); gap:1rem; margin-top:1.5rem; }
  figure { margin:0; min-width:0; }
  figcaption { color:var(--dim); font-size:.9rem; margin-top:.5rem; }
  .video { position:relative; display:block; max-width:48rem; margin:0 0 1.5rem; border:1px solid var(--line); border-radius:var(--radius-panel); overflow:hidden; color:var(--text); text-decoration:none; }
  .video img { display:block; width:100%; height:auto; }
  .video .play { display:inline-grid; place-items:center; width:1.9rem; height:1.9rem; margin-right:.6rem; vertical-align:middle; border-radius:50%; background:var(--accent); color:var(--ground); }
  .video-label { display:flex; align-items:center; padding:.6rem .9rem; background:var(--surface); font-weight:600; }
  .video:hover .video-label { color:var(--accent); }
  .demos img, .demos video { display:block; width:100%; aspect-ratio:16/10; object-fit:cover; object-position:top left; border:1px solid var(--line); border-radius:var(--radius-panel); background:var(--surface); }
  .history { margin-top:1.5rem; }
  .privacy { border-top:1px solid var(--line); padding-top:1rem; }
  @media (max-width:767px) { .hero,.feature,.steps,.demos { grid-template-columns:1fr; } .hero { min-height:0; } }
</style>
