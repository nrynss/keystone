<script lang="ts">
  import { onMount } from "svelte";
  import { DEFAULT_AUTH_CONFIG, REPO_URL, probeConfig, type AuthConfig } from "#lib/session.ts";

  // This page is gated to what this server actually stores (#74): the email-account words
  // appear only when email sign-in is configured here. Local mode has no config endpoint,
  // so they stay hidden there.
  let config = $state<AuthConfig>(DEFAULT_AUTH_CONFIG);
  onMount(() => {
    const controller = new AbortController();
    void probeConfig(controller.signal).then((c) => {
      if (!controller.signal.aborted) config = c;
    });
    return () => controller.abort();
  });
</script>

<svelte:head>
  <title>Privacy — Keystone</title>
</svelte:head>

<h1>Privacy</h1>
<p class="lede">
  What Keystone stores, where it lives, and how to have it deleted. This page describes the hosted
  server at keystone.nryn.dev; on a server you run yourself, the same files live in your own data
  directory.
</p>

<section aria-labelledby="stored-h">
  <h2 id="stored-h">What is stored</h2>

  <h3>Your study record</h3>
  <p>
    One graph file (<span class="num">.rl</span>) per student, holding your topics, questions, your
    answers exactly as you gave them, and the mastery changes they caused. Questions carry their
    answer keys in the same file, fixed when the question is made. Keystone returns a key through
    MCP to you and the connected AI only after that question has an answer. The raw file itself is
    readable by whoever operates the server (and by anyone who can open a shared copy of the file —
    use the keyless export to share a guide safely). Your record is never shared with another
    student: a signed-in student can only ever open their own.
  </p>

  <h3>Your sign-in record</h3>
  <p>
    Stored separately from study records.{#if config.github}{' '}For a GitHub account: GitHub's numeric user id (which
    never changes), your latest GitHub login and profile name, and your first and last sign-in.{/if}{#if config.email}{' '}For an email account: your normalised address (lower-cased; the email itself is sent to the address as you
    typed it), and your first and last sign-in. The address is kept for account identification and deletion confirmation.
    An address that asks for a code but never completes a sign-in is not stored: only a record
    keyed by a hash of that sign-in attempt is kept, holding a hash of the code and your account
    id (which is itself a hash of the address) — never the address itself in that record — and it
    expires within about 20 minutes.{/if}
  </p>
  {#if config.email}
    <p>
      One consequence worth knowing: GitHub and email accounts are not linked. Signing in with
      GitHub once and by email another time is two separate students with two study records, even if
      the GitHub account uses the same address — Keystone never reads a GitHub account's email
      address, and cannot merge the two.
    </p>

    <h3>Emailed sign-in codes</h3>
    <p>
      A code is emailed through Resend, the sending service, which as the sender sees the address it
      is sent to. Only a hash of the code is stored, bound to that sign-in attempt — never the code
      itself — and each code works once, for ten minutes, with at most five guesses.
    </p>
  {/if}

  <h3>Logs</h3>
  <p>
    The server logs to its own console (start-up lines, errors, and refused requests). Email account
    IDs in logs are unsalted SHA-256 hashes of lower-cased addresses: someone who knows an address
    can match it to its log lines. At the
    default log level, logs never carry answer keys. Protocol-level debug logging is off unless
    whoever runs the server turns it on deliberately; it can include your answers.
  </p>
</section>

<section aria-labelledby="where-h">
  <h2 id="where-h">Where it lives</h2>
  <p>
    The hosted server runs on a Hetzner server in Germany. The operator can read the raw study
    and sign-in files and any backups, including answer keys. Study files live in the operator's data directory (one
    <span class="num">&lt;student-id&gt;.rl</span> file per student), and sign-in data in its own
    separate <span class="num">.auth/auth.rl</span> file in the same directory tree, along with
    sessions, clients, grants, tokens and pending email-code hashes. On your own machine, the same files are in the
    <span class="num">--data</span> directory you chose (by default <span class="num">data/</span>) —
    the file is the record, and it can be moved or inspected with the Relate command line.
  </p>
</section>

<section aria-labelledby="retention-h">
  <h2 id="retention-h">Retention and backups</h2>
  <p>
    Your sign-in record and study file are kept while your account exists. Short-lived things
    clean themselves up: sign-in flows last minutes, expired{#if config.email}{' '}emailed codes and{' '}{/if}finished sessions
    are removed automatically, and a client registration that is never used is removed an hour
    after registering — or sooner if the cap on unused clients needs the space.
  </p>
  <p>
    Local backups require the operator's root-owned <span class="num">BACKUP_ENABLED=1</span>
    configuration. Off-box uploads also require the encrypted upload configuration and the systemd
    timer to be enabled; deployment installs that timer but does not activate it. When enabled, the
    server takes daily snapshots and retains the newest complete snapshot for each of
    14 UTC dates locally. This is a date-count limit rather than a strict age limit, so a missed
    snapshot can leave an older complete copy on disk. Encrypted copies are uploaded to a private Cloudflare R2 bucket in the EU;
    the bucket lifecycle deletes objects 14 days after upload. The uploader runs hourly and skips
    snapshots at least 24 hours old, so an uploaded copy can remain up to about 15 days after
    capture. These limits come from local date-based pruning, the upload age limit, and the bucket's
    upload-based lifecycle. The hosted restore process has not yet been verified, so backups should
    not be relied on as a complete recovery guarantee. Backups include personal data and answer keys.
  </p>
</section>

<section aria-labelledby="deletion-h">
  <h2 id="deletion-h">Deleting your data</h2>
  <p>
    On the hosted server, choose “Delete my account” at the bottom of your dashboard and confirm
    your identity as shown. This removes your study file and account, sessions, grants, tokens and
    pending email codes from the live data, and signs you out. A later sign-in starts a fresh record.
    Some internal usage-budget and lease records may remain after deletion. A retained backup may
    still contain deleted data; restoring it can bring that data back. When backups are enabled,
    local snapshots retain the newest complete copy for up to 14 UTC dates, while uploaded copies
    are scheduled for deletion 14 days after upload.
    On a server you run yourself, stop Keystone and delete the files in its data directory.
  </p>
  <p>
    Deleting an exported copy is the same either way: it is a file, and deleting the file deletes
    the copy. An export made without answer keys keeps your history and verbatim answers, with
    grading disabled in the copy.
  </p>
</section>

<section aria-labelledby="questions-h">
  <h2 id="questions-h">Questions</h2>
  <p>
    The <a href="/help">help page</a> covers how Keystone works day to day. The technical contract
    behind this page — exactly what is stored and why — is in the
    <a href={`${REPO_URL}/blob/main/docs/mcp.md`}>hosted-mode documentation</a>. If anything here
    is unclear, raise it on the <a href={REPO_URL}>repository</a>.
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
  p {
    line-height: 1.6;
    max-width: 42rem;
  }
  .lede {
    font-size: 1.125rem;
  }
</style>
