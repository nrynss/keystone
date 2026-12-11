<script lang="ts">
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
    Step-by-step setup for each client is on the <a href="/#connect">landing page</a> and in the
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
    (see the Codex card on the landing page), or leave it out and approve each write yourself.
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
  <div class="table-wrap">
    <table class="tools">
      <thead>
        <tr><th scope="col">Tool</th><th scope="col">What it does</th><th scope="col">Inputs</th><th scope="col">You might say</th></tr>
      </thead>
      <tbody>
        {#each TOOLS as tool (tool.name)}
          <tr>
            <td class="num">{tool.name}</td>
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
    There is no self-serve deletion yet. Ask the operator of the server you use to remove your
    sign-in record and study file — on a server you run yourself, stop Keystone and delete the
    files in its data directory. See the <a href="/privacy">privacy page</a>.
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
  h1 {
    font-size: clamp(1.8rem, 1.3rem + 2vw, 2.5rem);
    line-height: 1.25;
    font-weight: 650;
    margin: 0 0 0.75rem;
  }
  h2 {
    font-size: clamp(1.5rem, 1.1rem + 1.5vw, 2rem);
    line-height: 1.25;
    font-weight: 650;
    margin: 0 0 1rem;
  }
  h3 {
    font-size: 1.1rem;
    font-weight: 600;
    margin: 1.5rem 0 0.4rem;
  }
  section {
    margin-top: 3rem;
  }
  @media (min-width: 768px) {
    section {
      margin-top: 6rem;
    }
  }
  p,
  li {
    line-height: 1.6;
    max-width: 42rem;
  }
  .lede {
    font-size: 1.125rem;
    max-width: 42rem;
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
    max-width: 42rem;
  }
  .table-wrap {
    overflow-x: auto;
  }
  .tools {
    border-collapse: collapse;
    width: 100%;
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
  .tools th {
    background: var(--raised);
  }
</style>
