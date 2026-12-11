<script lang="ts">
  import ConceptGraph from "./ConceptGraph.svelte";
  import CopyButton from "./CopyButton.svelte";
  import MediaSlot from "./MediaSlot.svelte";
  import SchemaDiagram from "./SchemaDiagram.svelte";
  import { CLIENTS, HOSTED_URL, type ClientStatus } from "./clients";
  import { ASSISTANT_CTA } from "./format";
  import { TOOLS } from "./tools";
  import { onMount } from "svelte";
  import {
    CLIENTS_DOC_URL,
    DEFAULT_AUTH_CONFIG,
    GRAPH_MODEL_URL,
    MCP_DOC_URL,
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

  const pillLabel: Record<ClientStatus, string> = {
    verified: "Verified",
    connected: "Connected",
    untested: "Untested",
    parked: "Not available yet",
    local: "Local"
  };
</script>

<section class="hero" aria-labelledby="top-h">
  <div class="hero-copy">
    <h1 id="top-h">Your study guide, inside the AI you already use.</h1>
    <p class="subhead">
      Paste a chapter into your AI chat and Keystone turns it into topics in the order they build on
      each other, asks you questions, and keeps track of what you have mastered — then says what to
      study next, and why.
    </p>
    <p class="ctas">
      <a class="btn primary" href="#connect">Connect to your AI</a>
      <a
        class="btn"
        href={dashboardHref}
        aria-label={student && name ? `${dashboardLabel} for ${name}` : undefined}>{dashboardLabel}</a
      >
    </p>
    <p class="cta-note">
      {ASSISTANT_CTA} is all you need to say in your assistant to start a review.
    </p>
    <MediaSlot
      name="demo-video-poster"
      caption="Demo video — coming soon. The full demo will be a two-minute video; there is no video to watch yet."
    />
  </div>
  <div class="hero-graph">
    <ConceptGraph
      concepts={heroConcepts}
      edges={heroEdges}
      riskIds={[]}
      student="ann"
      selected={null}
      interactive={false}
    />
    <p class="graph-caption">
      From the sample guide: 13 topics built up over 56 days of study. Fractions is needed by 9
      other topics; all four shown here are mastered.
    </p>
  </div>
</section>

<section id="what" aria-labelledby="what-h">
  <h2 id="what-h">What it is</h2>
  <div class="cols">
    <div>
      <h3>A chapter becomes a topic map</h3>
      <MediaSlot name="what-map-01" compact caption="A pasted chapter, as topics and what each one needs first." />
      <p>
        You paste a chapter, notes or a syllabus. Your assistant adds its topics and the order they
        build on each other, so nothing is asked before its prerequisites are in place.
      </p>
    </div>
    <div>
      <h3>Answers that count</h3>
      <MediaSlot name="what-answers-01" compact caption="Multiple-choice, number and short answers, graded by Keystone." />
      <p>
        Keystone grades multiple-choice, number and short-answer questions itself, and only those
        correct answers count toward mastery. Open answers in your own words are read by your
        assistant and saved, but never count toward mastery.
      </p>
    </div>
    <div>
      <h3>What next, and why</h3>
      <MediaSlot name="what-next-01" compact caption="The next topic, with the reason it is next." />
      <p>
        Keystone suggests what to study next — the topics whose prerequisites are mastered, with a
        due check first — and explains what each topic still needs in plain words.
      </p>
    </div>
  </div>
</section>

<section id="session" aria-labelledby="session-h">
  <h2 id="session-h">A study session, step by step</h2>
  <ol class="steps">
    <li>
      <h3>1. Paste a chapter</h3>
      <MediaSlot name="session-paste-01" caption="The chapter goes into the chat; the tool that records it is add_material." />
      <p>You paste a page or two of notes and ask your assistant to use Keystone.</p>
    </li>
    <li>
      <h3>2. Topics and their order appear</h3>
      <MediaSlot name="session-topics-01" caption="Topics are added with what each one needs first (add_concepts)." />
      <p>Fractions before ratios, ratios before percentages — the order the chapter itself states.</p>
    </li>
    <li>
      <h3>3. Answer questions</h3>
      <MediaSlot name="session-answer-01" caption="One question at a time (get_question, then submit_answer with your answer exactly as given)." />
      <p>Your answer is recorded word for word, and Keystone grades it.</p>
    </li>
    <li>
      <h3>4. A topic is held back, and the checklist says why</h3>
      <MediaSlot name="session-gate-why-01" caption="Why Percentages is not ready yet (the why tool): the gate checklist — score, days and questions — says what is still needed, here correct answers on another day and Ratios mastered first." />
      <p>
        A topic counts as mastered only with a score of at least 8, correct answers to at least 2
        different questions on at least 3 different days, spread over time. The checklist shows
        what is left, in plain words.
      </p>
    </li>
    <li>
      <h3>5. A topic needs practice again</h3>
      <MediaSlot
        name="session-slip-01"
        caption="From a guide with three weeks of history (the sample guide): Fractions needs practice again, so topics built on it are worth rechecking."
      />
      <p>
        If your latest answer on a mastered topic, or one due for a quick check, is wrong, that topic
        needs practice again. Topics built on it are worth rechecking, and a topic you have not
        started that needs it first is Not ready yet.
      </p>
    </li>
    <li>
      <h3>6. What next matches the dashboard</h3>
      <MediaSlot name="session-next-01" caption="The chat's suggestion (next_to_study) and the dashboard's Today list agree." />
      <p>
        Coming back tomorrow is part of the plan: {ASSISTANT_CTA}.
      </p>
    </li>
  </ol>
</section>

<section id="connect" aria-labelledby="connect-h">
  <h2 id="connect-h">Connect to your AI</h2>
  <p class="prose">
    Keystone connects to AI chats over MCP (Model Context Protocol, the standard AI apps use to
    connect to tools). On the hosted server every client uses the same URL; you sign in{' '}{#if config.github && config.email}with GitHub or an emailed code{:else if config.github}with GitHub{:else if config.email}with an emailed code{:else}at the sign-in page{/if}, and the sign-in chooses your study record. There is no client id or secret
    to copy: clients register themselves and send you to the sign-in page.
  </p>
  <CopyButton field text={HOSTED_URL} label="Hosted MCP URL" />
  <p class="prose small">
    Status words below are from the client trials (docs/clients.md, December 2026): <strong>Verified</strong>
    means a full study session ran with no tool errors; <strong>Connected</strong> means the client signed
    in and called tools but the full session has not been run yet; <strong>Untested</strong> means the setup
    comes from the client's own docs only; <strong>Not available yet</strong> means the provider does not
    currently offer it or the connection is parked (see the card's reason); <strong>Local</strong> means it
    runs on your own machine.
  </p>
  <div class="cards">
    {#each CLIENTS as card (card.id)}
      <article class="card">
        <h3>{card.name}</h3>
        <p><span class="pill" data-status={card.status}>{pillLabel[card.status]}</span></p>
        <p class="where">{card.where}</p>
        <p class="note">{card.note}</p>
        <MediaSlot name={card.media} compact />
        <details>
          <summary>Set up {card.name}</summary>
          <ol class="card-steps">
            {#each card.steps as step (step)}
              <li>{step}</li>
            {/each}
          </ol>
          {#if card.copyText.startsWith("http")}
            <p><CopyButton text={card.copyText} label={card.copyLabel} /></p>
          {:else}
            <pre class="num snippet">{card.copyText}</pre>
            <p><CopyButton text={card.copyText} label={card.copyLabel} /></p>
          {/if}
        </details>
        <p class="check"><strong>Check it connected:</strong> {card.check.replaceAll("`", "")}</p>
      </article>
    {/each}
  </div>
  <p class="prose">
    One thing to know: a second Keystone process for the same student cannot open the same
    store. Use the dashboard that the running process printed at start-up; see <a href="/help#troubleshooting"
      >troubleshooting on the help page</a
    >.
  </p>
</section>

<section id="dashboard" aria-labelledby="dashboard-h">
  <h2 id="dashboard-h">Your dashboard</h2>
  <p class="prose">
    The dashboard is a web page in your browser, and it updates as you answer in chat. It opens on
    <strong>Today</strong>: what is due for a quick check and what is ready to answer next. Your topics
    are grouped as Practising, Ready to start, Not ready yet and Mastered, with what each one still
    needs underneath it — for example “Check Fractions first” or “Master Ratios first”. Below that:
    what your next topics unlock, the topic map, and your answer history.
  </p>
  <div class="cols two">
    <MediaSlot name="dashboard-today-01" caption="Today: due checks first, then topics ready to answer." />
    <MediaSlot name="dashboard-topics-01" caption="Topics by group, with the next step for each topic in plain words." />
    <MediaSlot name="dashboard-unlocks-01" caption="What unlocks next: master Ratios and Percentages unlocks…" />
    <MediaSlot name="dashboard-map-01" caption="The topic map, history, and the developer toggle that reveals the queries behind the page." />
  </div>
  <p>
    <a
      class="btn primary"
      href={dashboardHref}
      aria-label={student && name ? `${dashboardLabel} for ${name}` : undefined}>{dashboardLabel}</a
    >
  </p>
</section>

<section id="how-it-works" aria-labelledby="how-h">
  <h2 id="how-h">How it works</h2>
  <p class="prose">
    One Relate graph file (a <span class="num">.rl</span> file) per student holds everything: the
    material, the topics, the questions, your answers and the mastery changes they caused. Named
    Cypher queries read and update it; grading an answer and updating mastery commit together in
    one step. A graph fits because the questions Keystone must answer are walks: what does this
    topic need first, what else rests on it, and where is the chain broken?
  </p>
  <SchemaDiagram />
  <p class="prose small">
    Excerpts from the named queries Keystone runs — <span class="num">next_to_study</span> (which
    topics are ready to study) and <span class="num">questions_evidence</span> (the answers that
    count toward mastery for one topic), verbatim from the query files:
  </p>
  <p class="num query-name">queries/next_to_study.cypher</p>
  <pre class="num snippet">// Frontier concepts ready to study: not mastered, with every direct prerequisite mastered.
MATCH (c:Concept)
WHERE c.status &lt;&gt; 'mastered' AND c.retired_at IS NULL
OPTIONAL MATCH (c)-[:REQUIRES]->(p:Concept)
  WHERE p.retired_at IS NULL
WITH c, collect(p) AS prereqs
WHERE all(p IN prereqs WHERE p.status = 'mastered')
OPTIONAL MATCH (a:Answer)-[:ANSWERS]->(:Question)-[:TESTS]->(c)
  WHERE a.grader = 'keystone'
WITH c, max(a.answered_at) AS last_practiced_at, count(DISTINCT a) AS evidence_count
// … then ordered by urgency, dependents, and longest since practice</pre>
  <p class="num query-name">queries/questions_evidence.cypher</p>
  <pre class="num snippet">MATCH (a:Answer)-[:ANSWERS]->(q:Question)-[:TESTS]->(c:Concept {'{'}id: $concept_id{'}'})
WHERE a.grader = 'keystone'
RETURN a.id AS id, a.seq AS seq, q.id AS question_id, a.question_kind AS question_kind,
       a.correct AS correct, a.answered_at AS answered_at, a.day AS day
ORDER BY seq</pre>
  <p class="prose small">
    The same queries can be run by hand in the database: the dashboard's developer toggle shows
    the query behind each panel. For how the graph is the backbone of the whole record — the
    model, the queries Keystone runs on the sample guide, and what it measured —
    see <a href="/relate">Built on Relate</a>. Read more in the <a href={GRAPH_MODEL_URL}>graph model</a>, the
    <a href={MCP_DOC_URL}>MCP contract</a> and the <a href={CLIENTS_DOC_URL}>client setup guide</a>.
  </p>
</section>

<section id="tools" aria-labelledby="tools-h">
  <h2 id="tools-h">Tools</h2>
  <p class="prose">
    Your assistant reaches Keystone through {TOOLS.length} tools. These are for the assistant, not for you to
    call by hand — you just ask in chat. A tool marked <strong>Read-only</strong> never changes your
    record; the others (<strong>Writes</strong>) do, so your chat may ask you to confirm those. The full list with inputs is on the
    <a href="/help#tools">help page</a>.
  </p>
  <table class="tools">
    <thead>
      <tr><th scope="col">Tool</th><th scope="col">What it does</th><th scope="col">You might say</th></tr>
    </thead>
    <tbody>
      {#each TOOLS.slice(0, 6) as tool (tool.name)}
        <tr>
          <td class="num"
            >{tool.name}
            <span class="tool-kind" data-readonly={tool.annotations.readOnlyHint}
              >{tool.annotations.readOnlyHint ? "Read-only" : "Writes"}</span
            ></td
          >
          <td>{tool.description}</td>
          <td>“{tool.example}”</td>
        </tr>
      {/each}
    </tbody>
  </table>
  <details>
    <summary>Show all {TOOLS.length} tools</summary>
    <table class="tools">
      <thead>
        <tr><th scope="col">Tool</th><th scope="col">What it does</th><th scope="col">You might say</th></tr>
      </thead>
      <tbody>
        {#each TOOLS.slice(6) as tool (tool.name)}
          <tr>
            <td class="num"
              >{tool.name}
              <span class="tool-kind" data-readonly={tool.annotations.readOnlyHint}
                >{tool.annotations.readOnlyHint ? "Read-only" : "Writes"}</span
              ></td
            >
            <td>{tool.description}</td>
            <td>“{tool.example}”</td>
          </tr>
        {/each}
      </tbody>
    </table>
  </details>
</section>

<section id="privacy-home" aria-labelledby="privacy-home-h">
  <h2 id="privacy-home-h">Privacy, in one paragraph</h2>
  <p class="prose">
    Your study record is one file per student on the server you use; on the hosted server it is
    never shared with another student, and no other student can open it. Sign-in stores only what
    it needs:{#if config.github}{' '}for GitHub, your numeric id, login and profile name{/if}{#if config.github && config.email};{/if}{#if config.email}{' '}for email sign-in, your address{/if}{#if !config.github && !config.email}{' '}your sign-in details{/if}. Answer keys
    are never shown before you answer. Read the <a href="/privacy">privacy page</a> for where everything
    lives and how to get your data deleted.
  </p>
</section>

<section id="help-teaser" aria-labelledby="help-teaser-h">
  <h2 id="help-teaser-h">Help and frequently asked questions</h2>
  <p class="prose">
    New to this? The <a href="/help">help page</a> explains how Keystone works — how to start, the daily
    rhythm, how mastery is earned, and what to do about a topic added by mistake — with the full tool
    reference and connection troubleshooting.
  </p>
</section>

<section class="final" aria-labelledby="final-h">
  <h2 id="final-h">Start with one chapter</h2>
  <p class="prose">
    Paste a chapter into your AI chat and say: “Use Keystone: turn these notes into topics and
    questions, then ask me the first one.”
  </p>
  <p class="ctas">
    <a class="btn primary" href="#connect">Connect to your AI</a>
    <a
      class="btn"
      href={dashboardHref}
      aria-label={student && name ? `${dashboardLabel} for ${name}` : undefined}>{dashboardLabel}</a
    >
  </p>
</section>

<style>
  section {
    margin-top: 3rem;
  }
  @media (min-width: 768px) {
    section {
      margin-top: 6rem;
    }
  }
  h2 {
    font-size: clamp(1.5rem, 1.1rem + 1.5vw, 2rem);
    line-height: 1.25;
    font-weight: 650;
    margin: 0 0 1rem;
  }
  h3 {
    font-size: 1.2rem;
    font-weight: 600;
    line-height: 1.25;
    margin: 0 0 0.5rem;
  }
  .hero {
    margin-top: 1rem;
    display: grid;
    gap: 2rem;
  }
  @media (min-width: 1200px) {
    .hero {
      grid-template-columns: 1fr 1.2fr;
      align-items: start;
    }
  }
  .hero h1 {
    font-size: clamp(2rem, 1.2rem + 3vw, 3.25rem);
    line-height: 1.25;
    font-weight: 650;
    margin: 0 0 1rem;
  }
  .subhead {
    font-size: 1.125rem;
    line-height: 1.55;
    margin: 0 0 1.5rem;
    max-width: 42rem;
  }
  .ctas {
    display: flex;
    gap: 0.75rem;
    flex-wrap: wrap;
    margin: 0 0 1rem;
  }
  .final .ctas {
    justify-content: center;
  }
  .btn {
    display: inline-block;
    padding: 0.65rem 1.25rem;
    border: 1px solid var(--line);
    border-radius: var(--radius-control);
    background: var(--surface);
    color: var(--text);
    text-decoration: none;
    font-weight: 600;
  }
  .btn.primary {
    background: var(--accent);
    border-color: var(--accent);
    color: var(--on-accent);
  }
  .cta-note {
    color: var(--dim);
    margin: 0 0 1.25rem;
  }
  .graph-caption {
    color: var(--dim);
    font-size: 0.85rem;
    margin: 0.5rem 0 0;
  }
  .hero-graph {
    border: 1px solid var(--line);
    border-radius: var(--radius-panel);
    background: var(--surface);
    padding: 1rem;
  }
  .cols {
    display: grid;
    gap: 1.5rem;
  }
  @media (min-width: 768px) {
    .cols {
      grid-template-columns: repeat(3, 1fr);
    }
    .cols.two {
      grid-template-columns: repeat(2, 1fr);
    }
  }
  .steps {
    list-style: none;
    padding: 0;
    margin: 0;
    display: grid;
    gap: 2rem;
  }
  @media (min-width: 768px) {
    .steps {
      grid-template-columns: repeat(2, 1fr);
    }
  }
  .prose {
    max-width: 42rem;
    line-height: 1.6;
  }
  .small {
    font-size: 0.85rem;
    color: var(--dim);
  }
  .cards {
    display: grid;
    gap: 1rem;
    margin-top: 1.5rem;
  }
  @media (min-width: 768px) {
    .cards {
      grid-template-columns: repeat(3, 1fr);
    }
  }
  .card {
    border: 1px solid var(--line);
    border-radius: var(--radius-panel);
    background: var(--surface);
    padding: 1rem;
    display: grid;
    gap: 0.6rem;
    align-content: start;
  }
  .card h3 {
    margin: 0;
  }
  .card p {
    margin: 0;
  }
  .pill {
    display: inline-block;
    padding: 0.1em 0.6em;
    border: 1px solid var(--line);
    border-radius: 999px;
    background: var(--raised);
    color: var(--dim);
    font-size: 0.8rem;
    font-weight: 600;
  }
  .pill[data-status="verified"] {
    color: var(--ok);
    background: var(--ok-soft);
    border-color: var(--ok);
  }
  .pill[data-status="parked"] {
    color: var(--faint);
  }
  .tool-kind {
    display: inline-block;
    margin-left: 0.4rem;
    padding: 0.05em 0.5em;
    border: 1px solid var(--line);
    border-radius: 999px;
    background: var(--raised);
    color: var(--dim);
    font-size: 0.78rem;
    font-weight: 600;
    white-space: nowrap;
  }
  .tool-kind[data-readonly="true"] {
    color: var(--ok);
    border-color: var(--ok);
  }
  .where {
    color: var(--dim);
    font-size: 0.85rem;
  }
  .note {
    font-size: 0.9rem;
  }
  .card-steps {
    margin: 0.5rem 0;
    padding-left: 1.25rem;
    display: grid;
    gap: 0.4rem;
    font-size: 0.9rem;
  }
  details summary {
    cursor: pointer;
    font-weight: 600;
    color: var(--accent);
    padding: 0.3rem 0;
  }
  .query-name {
    color: var(--dim);
    font-size: 0.85rem;
    margin: 1rem 0 0.3rem;
  }
  .snippet {
    background: var(--sunken);
    border: 1px solid var(--line-soft);
    border-radius: var(--radius-control);
    padding: 0.75rem;
    overflow-x: auto;
    font-size: 0.82rem;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .check {
    font-size: 0.9rem;
    color: var(--dim);
  }
  .tools {
    border-collapse: collapse;
    width: 100%;
    font-size: 0.9rem;
    margin-top: 1rem;
  }
  .tools th,
  .tools td {
    border: 1px solid var(--line-soft);
    padding: 0.5rem 0.65rem;
    text-align: left;
    vertical-align: top;
    overflow-wrap: anywhere;
  }
  .tools th {
    background: var(--raised);
  }
  .final {
    text-align: center;
  }
  .final .prose {
    margin-left: auto;
    margin-right: auto;
  }
</style>
