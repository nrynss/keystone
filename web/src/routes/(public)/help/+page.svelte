<script lang="ts">
  import MediaSlot from "#lib/MediaSlot.svelte";
  import { CLIENTS, type ClientStatus } from "#lib/clients.ts";
  const pillLabel: Record<ClientStatus, string> = { verified: "Verified", connected: "Connected", untested: "Untested", parked: "Not available yet", local: "Local" };
  import CopyButton from "#lib/CopyButton.svelte";
  import {
    ASSISTANT_CTA,
    DAILY,
    DASHBOARD,
    EXAMPLES,
    MASTERY,
    MISTAKES,
    START_WAYS,
    WHAT
  } from "#lib/guide.ts";
  import { onMount } from "svelte";
  import { HOSTED_URL } from "#lib/clients.ts";
  import { TOOLS } from "#lib/tools.ts";
  import { DEFAULT_AUTH_CONFIG, probeConfig, type AuthConfig } from "#lib/session.ts";

  // Email sign-in is claimed below only when this server has it configured (#74; local mode
  // has no config endpoint, so it stays unclaimed there).
  let config = $state<AuthConfig>(DEFAULT_AUTH_CONFIG);
  onMount(() => {
    const controller = new AbortController();
    void probeConfig(controller.signal).then((c) => {
      if (!controller.signal.aborted) config = c;
    });
    return () => controller.abort();
  });

  // The mastery text, broken into paragraphs at its sentence-group boundaries.
  const masteryParagraphs = MASTERY.split(
    /(?=To master a topic|After a topic needs practice again|On your dashboard)/
  ).filter((p) => p.trim().length > 0);

  const chatgptRegister =
    'curl -s -X POST https://keystone.nryn.dev/oauth/register -H \'content-type: application/json\' -d \'{"client_name":"ChatGPT","redirect_uris":["https://chatgpt.com/connector_platform_oauth_redirect"],"token_endpoint_auth_method":"none","grant_types":["authorization_code","refresh_token"],"response_types":["code"]}\'';
</script>

<svelte:head>
  <title>Help — Keystone</title>
</svelte:head>

<h1>Help</h1>
<p class="lede">
  {WHAT} The same words are in the <span class="num">help</span> tool in your chat, so you can ask
  either place.
</p>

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


<section id="client-guides" aria-labelledby="connect-h">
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


<section id="start" aria-labelledby="start-h">
  <h2 id="start-h">Getting started</h2>
  <p>Three ways to begin:</p>
  <ol>
    {#each START_WAYS as way (way)}
      <li>{way}</li>
    {/each}
  </ol>
  <p>Things you can say:</p>
  <ul>
    {#each EXAMPLES as example (example)}
      <li>{example}</li>
    {/each}
  </ul>
  <p>
    To start a review in any assistant: <strong>{ASSISTANT_CTA}</strong>.
  </p>
</section>

<section id="daily" aria-labelledby="daily-h">
  <h2 id="daily-h">Your daily rhythm</h2>
  <p>{DAILY}</p>
</section>

<section id="mastery" aria-labelledby="mastery-h">
  <h2 id="mastery-h">How mastery works</h2>
  {#each masteryParagraphs as paragraph (paragraph.slice(0, 24))}
    <p>{paragraph}</p>
  {/each}
</section>

<section id="dashboard" aria-labelledby="dashboard-h">
  <h2 id="dashboard-h">Your dashboard</h2>
  <p>{DASHBOARD}</p>
</section>

<section id="mistakes" aria-labelledby="mistakes-h">
  <h2 id="mistakes-h">Mistakes and duplicates</h2>
  <p>{MISTAKES}</p>
</section>

<section id="connect-help" aria-labelledby="connect-help-h">
  <h2 id="connect-help-h">Connecting</h2>
  <p>
    Every remote client uses the same hosted URL. Clients register themselves and send you to
    Keystone's sign-in page{#if config.github && config.email}{' '}(GitHub or an emailed code){/if}{#if config.github && !config.email}{' '}(GitHub){/if}{#if !config.github && config.email}{' '}(an emailed code){/if}, then a consent page naming the client.
  </p>
  <CopyButton field text={HOSTED_URL} label="Hosted MCP URL" />
  <p>
    Step-by-step setup for each client is in the <a href="#client-guides">client guides above</a> and in the
    <a href="https://github.com/nrynss/keystone/blob/main/docs/clients.md">client setup guide</a>.
  </p>
</section>

<section id="troubleshooting" aria-labelledby="troubleshooting-h">
  <h2 id="troubleshooting-h">Troubleshooting connections</h2>

  <h3>“This student’s store is open in another Keystone process”</h3>
  <p>
    One Keystone process holds a student's store at a time, file lock and all. Use the dashboard
    the running process printed at start-up (or the link in a tool result), and close the other
    session. Nothing is cached on the refusal: it works again as soon as the other process exits.
    Two chat clients configured with the same student and data directory cannot both run — give
    each its own student, or use one <span class="num">keystone serve --http</span> server.
  </p>

  <h3>ChatGPT: creating the plugin fails</h3>
  <p>
    With dynamic registration ChatGPT never calls Keystone's registration endpoint, so creating
    fails inside ChatGPT (checked 2026-12-10). Register the client yourself instead — this prints
    a <span class="num">client_id</span>:
  </p>
  <pre class="num snippet">{chatgptRegister}</pre>
  <p><CopyButton text={chatgptRegister} label="Copy the ChatGPT registration command" /></p>
  <p>
    Then, in ChatGPT's OAuth advanced settings, choose User-Defined OAuth Client, paste the
    <span class="num">client_id</span>, leave the secret empty, set the token endpoint auth method to
    <span class="num">none</span>, keep the scope <span class="num">keystone</span>, and create and
    connect within the hour. The callback must be exactly
    <span class="num">https://chatgpt.com/connector_platform_oauth_redirect</span>.
  </p>

  <h3>Gemini: signs in, lists tools, then says it cannot connect</h3>
  <p>
    Known since 2026-12-10 and still being worked on (#12): registration, sign-in and every
    request succeed, but Gemini then reports “We had trouble connecting to this server”. Use
    another client for now.
  </p>

  <h3>Claude custom connector talks to a local server</h3>
  <p>
    It cannot: remote connectors connect from Anthropic's cloud, so a loopback address will never
    work there. Run Keystone locally over stdio for Claude Desktop, and use the custom connector
    only for the hosted server. On Claude's free plan you are limited to one custom connector.
  </p>

  <h3>Codex asks before every Keystone call</h3>
  <p>
    Interactive Codex asks for approval before write tools. For headless runs nobody can answer,
    so set <span class="num">default_tools_approval_mode = "approve"</span> for the Keystone server
    (see the Codex card above), or leave it out and approve each write yourself.
  </p>

  <h3>opencode keeps Keystone running afterwards</h3>
  <p>
    opencode's background service keeps the Keystone process it started alive after a run ends, so
    a separate dashboard on the same data directory gets the store-in-use error above. Use the
    dashboard inside that process — tool results link to it.
  </p>

  <h3>Nothing connects at all</h3>
  <p>
    Turn Keystone on in the chat's connector list, then ask for <span class="num">progress</span>.
    If that fails, read the client's own logs: Claude Desktop keeps <span class="num">mcp.log</span>
    and <span class="num">mcp-server-keystone.log</span> (Keystone's start-up line, with its dashboard
    address, is in the second one).
  </p>
</section>

<section id="tools" aria-labelledby="tools-h">
  <h2 id="tools-h">Tool reference</h2>
  <p class="small">
    Every tool your assistant can call, as the server offers it. Inputs are summarised here; the
    server checks them and refuses anything else.
  </p>
  <!-- svelte-ignore a11y_no_noninteractive_tabindex: the labelled region is keyboard-scrollable -->
  <div class="table-wrap" role="region" aria-label="Scrollable tool reference table" tabindex="0">
    <table class="tools">
      <thead>
        <tr><th scope="col">Tool</th><th scope="col">What it does</th><th scope="col">Inputs</th><th scope="col">You might say</th></tr>
      </thead>
      <tbody>
        {#each TOOLS as tool (tool.name)}
          <tr>
            <td class="num"><span class="tool-name">{tool.name}</span><span class="tool-mode">{tool.annotations.readOnlyHint ? "Read-only" : "Writes"}</span></td>
            <td>{tool.description}</td>
            <td>{tool.inputs}</td>
            <td>“{tool.example}”</td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
</section>

<section id="faq" aria-labelledby="faq-h">
  <h2 id="faq-h">Frequently asked questions</h2>

  <h3>How do I sign in?</h3>
  <p>
    {#if config.github && config.email}
      With GitHub, or with a one-time code emailed to you — the sign-in page offers both.
    {:else if config.github}
      With GitHub, on the sign-in page.
    {:else if config.email}
      With a one-time code emailed to you, on the sign-in page.
    {/if}
    Either way Keystone issues its own session; you stay signed in to the dashboard for a week, and your AI
    clients renew their own access.
  </p>

  {#if config.email}
    <h3>Are my GitHub and email records the same?</h3>
    <p>
      No. GitHub and email accounts are not linked: signing in with GitHub once and by email another
      time is two separate students with two study records, even if the GitHub account uses that same
      address. Keystone never reads a GitHub account's email address, and has no way to merge the
      two records. Pick one sign-in method and keep using it.
    </p>
  {/if}

  <h3>What time zone counts as a “day”?</h3>
  <p>
    Answers are counted on your local day, in the study time zone recorded when your record was
    created. On the hosted server you choose it on the consent page, and a
    <span class="num">?tz=Asia/Kolkata</span> on the MCP URL wins over that; with neither, the
    server's own configured time zone is used. An answer just after midnight in that zone counts
    for the new day — recomputing days in UTC would disagree, so the stored local day is what
    mastery uses.
  </p>

  <h3>Are there limits on my record?</h3>
  <p>
    On the hosted server, per account: at most 20 live client connections (a new one signs out
    the oldest), 8 chat sessions and 10 dashboard sessions at once (a new one ends the oldest),
    and completed sign-ins limited to 10 at once, then 1 every 2 minutes. Per network address,
    sign-in attempts are limited to 10 sign-in starts in 6 seconds (a further start is refused
    with a wait).{#if config.email}{' '}Emailed codes are limited to 5 an hour per address, with 5 guesses per code.{/if}
    One study record holds at most 10,000 topics, 50,000 questions and 100,000 answers. These
    limits stop one account from filling the server; ordinary study never reaches them.
  </p>

  <h3>Can I export my guide without answer keys?</h3>
  <p>
    Yes. An exported copy keeps your topics, questions and full answer history, but the keys are
    removed and grading is disabled in it — safe to share or inspect:
  </p>
  <pre class="num snippet">keystone export --without-keys samples/algebra.rl algebra-without-keys.rl</pre>
  <p>
    (With your own file instead of the sample, and the second path where the copy should go.)
  </p>

  <h3>Can I delete a topic?</h3>
  <p>
    You can retire it: ask your assistant to retire the topic, and it leaves your study lists and
    progress and stops holding back topics built on it. Its questions and answers stay in your
    record, and you can ask for it back at any time. A duplicate is better merged into the right
    topic (its questions and answers move across). See <a href="#mistakes">Mistakes and
    duplicates</a> above.
  </p>

  <h3>Can I delete my account and data?</h3>
  <p>
    On the hosted server, choose “Delete my account” at the bottom of your dashboard and confirm.
    On a server you run yourself, stop Keystone and delete the files in its data directory.
    See the <a href="/privacy">privacy page</a> for backups and retention.
  </p>

  <h3>Why is a topic “Not ready yet”?</h3>
  <p>
    Because it is still waiting on an earlier topic: the dashboard says “Check X first” when that
    earlier topic is due for a quick check, and “Master X first” otherwise. (A topic with nothing
    left to master first is “Ready to start”, however many days it still needs.) Ask your assistant
    “why” for the exact checklist. See <a href="#mastery">How mastery works</a>.
  </p>
</section>

<style>
  p,
  li {
    line-height: 1.6;
    max-width: var(--prose-width);
  }
  .lede {
    font-size: 1.125rem;
    max-width: var(--prose-width);
  }
  .small {
    font-size: 0.85rem;
    color: var(--dim);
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
    max-width: none;
  }
  .table-wrap {
    overflow-x: auto;
  }
  .tools {
    border-collapse: collapse;
    width: 100%;
    min-width: 56rem;
    font-size: 0.9rem;
  }
  .tools th,
  .tools td {
    border: 1px solid var(--line-soft);
    padding: 0.5rem 0.65rem;
    text-align: left;
    vertical-align: top;
    overflow-wrap: anywhere;
  }
  .tools th { white-space: nowrap; }
  .tools td:first-child { white-space: nowrap; overflow-wrap: normal; }
  .tool-mode { display:block; font:600 .7rem var(--font-ui); color:var(--dim); }
  .tools td:nth-child(2) { min-width: 20rem; }
  .tools td:nth-child(3) { min-width: 15rem; }
  .tools td:nth-child(4) { min-width: 18rem; }
  .tools th {
    background: var(--raised);
  }
  .cards, .steps { display:grid; grid-template-columns:repeat(auto-fit,minmax(min(100%,18rem),1fr)); gap:1rem; padding:0; list-style:none; }
  .card, .steps li { background:var(--surface); border:1px solid var(--line); border-radius:var(--radius-panel); padding:1rem; min-width:0; }
  .card h3, .steps h3 { margin-top:0; }
  .card p, .steps p { max-width:none; }
  .pill { color:var(--accent); font-weight:700; }
  .table-wrap { max-width:100%; }
</style>
