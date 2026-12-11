# Client setup

How to connect an AI chat client to Keystone, for each client: a config to copy, how to check
that it connected, and known issues. This page is owned by
[issue #12](https://github.com/nrynss/keystone/issues/12), which keeps the run results;
[mcp.md](mcp.md) is the contract (tools, errors, the HTTP and hosted modes).

Two ways in:

* **Local, over stdio.** The client starts `keystone serve --stdio` for one student on your
  machine. The data stays in `--data`, the dashboard runs inside the same process, and no account
  is needed. Build the binary first (README, *Setup and run*); the examples use
  `/path/to/keystone` for it and `/home/you/keystone` for the data directory. Use absolute paths:
  clients start the server from a working directory you do not choose.
* **Remote, the hosted server.** A connector pointed at `https://keystone.nryn.dev/mcp` (the
  public route, [mcp.md, *Hosted*](mcp.md#hosted-public-mode)). You sign in with GitHub (or an
  emailed code, on a server with email sign-in turned on), and the token chooses your student.
  The hosted server has open sign-up; a self-hosted one may restrict sign-in with an allowlist.
  The per-student URL
  `/students/{id}/mcp` is loopback only and is 404 on the public host.

## Status

Mirrors the matrix in #12. **Verified** means a real client ran the full scripted session (add
material, concepts and questions, answer, then `next_to_study`, `why`, `at_risk`, `progress`)
with no tool errors. **Connected** means the client signed in to the hosted server and called
Keystone's tools, but the full scripted session has not been run yet. Everything else is
**untested** until #12 says otherwise; its config below
comes from the client's own `--help` or official docs, as cited.

| Client | Transport | Status | Run |
|---|---|---|---|
| Claude Code | stdio | **verified** | 2.1.241, 2026-12-10, 11 tool calls, 0 errors |
| Codex CLI | stdio | **verified** | 0.159.3 (`gpt-6.1-sol`), 2026-12-10, 11 tool calls, 0 errors |
| opencode | stdio | **verified** | 2.4.6, 2026-12-10, 10 tool calls, 0 errors |
| Claude Desktop | stdio | untested | |
| Gemini CLI | stdio | untested | |
| Cursor | stdio | untested | |
| VS Code | stdio | untested | |
| Claude (web, Desktop, mobile) | remote connector | **connected** | claude.ai in Vivaldi, 2026-12-10: DCR, GitHub sign-in, `next_to_study` and `add_concepts` |
| ChatGPT | remote connector | **connected** | Web, 2026-12-10, only with a user-defined client (see ChatGPT, below) |
| Gemini app | remote connector | **parked** | 2026-12-10: signs in and lists tools, then reports it cannot connect; every request succeeds (#12) |
| Grok | remote connector | **connected** | grok.com, 2026-12-10: DCR, GitHub sign-in, tools listed |
| opencode | remote | **connected** | 2.5.0, 2026-12-11: OAuth (loopback), `progress` with the dashboard link |
| Claude Code, Codex CLI, Cursor | remote | not planned | owner's scope decision, 2026-12-10 (#12) |

## The one-process rule

**A student's store is open in one Keystone process at a time.** A `.rl` file is locked whole by
the process that opens it (Relate's file lock), so a second process cannot read it, not even to
show the dashboard. In practice:

* **Use the dashboard of the process that holds the store.** `keystone serve --stdio` runs the
  dashboard in the same process by default, on `--addr` (default `127.0.0.1:7878`; if that port is
  taken it picks a free one). Its address is on stderr at startup,
  `dashboard on http://127.0.0.1:7878/students/ann (data: ...)`, and tool results link to it.
  Where a client keeps the server's stderr (Claude Desktop's `mcp-server-keystone.log`, say),
  the line is there.
* `--no-dashboard` runs the MCP server without the dashboard (tools then return no links). Use it
  when you do not want a port opened, not as a way to run the dashboard separately: a separate
  `keystone serve` on the same data directory still cannot read a student whose stdio session is
  running.
* **What you see when the rule is broken.** A dashboard (or `serve --http`) in another process
  answers `409` with `{"code":"store_in_use","error":"this student's store is open in another
  Keystone process; close that session or use its dashboard"}` and the page says the same. MCP
  tools return the tool error `store_in_use`. Nothing is cached on the refusal, so it works again
  as soon as the other process exits; the page retries every minute.
* **The other way round.** A separate `keystone serve` dashboard that has already shown a student
  keeps that store open, so a client starting `serve --stdio` for the same student then fails at
  startup with `cannot open student ...`. Stop that dashboard first.
* **Two clients, one student.** Two clients configured with the same `--student` and `--data`
  cannot both run: the second fails at startup. Give each client its own student (or data
  directory), or use one `keystone serve --http` and point every client at its
  `http://127.0.0.1:7878/students/{id}/mcp` URL ([mcp.md](mcp.md#streamable-http)).

## Local clients (stdio)

The command every client runs:

```sh
/path/to/keystone serve --stdio --student ann --data /home/you/keystone
```

Add `--embedder bge` for semantic recall (it downloads about 128 MB once) or `--no-dashboard`; see
[mcp.md, *Running it*](mcp.md#running-it). A client that stops right after startup and shows
`cannot open student` is the one-process rule above.

### Claude Code

Verified with 2.1.241 (`claude mcp add --help`, `claude --help`).

```sh
claude mcp add keystone -- /path/to/keystone serve --stdio --student ann --data /home/you/keystone
```

`--scope` picks where it is saved (`local`, the default, `user` or `project`). For one run
without saving anything, put the server in a JSON file and pass it with `--mcp-config`:

```json
{ "mcpServers": { "keystone": {
    "command": "/path/to/keystone",
    "args": ["serve", "--stdio", "--student", "ann", "--data", "/home/you/keystone"] } } }
```

```sh
claude -p --mcp-config keystone.json --strict-mcp-config --allowedTools mcp__keystone "..."
```

This is the form the verified run used: `--strict-mcp-config` ignores every other MCP server and
`--allowedTools mcp__keystone` lets a headless run call Keystone's tools without prompting.

**Check it connected:** `claude mcp list` health-checks configured servers and `claude mcp get
keystone` shows one; inside a session, `/mcp` lists it with its tools.

**Known issues:** none from the run.

### Claude Desktop

Untested. From the MCP docs' Claude Desktop guide
([modelcontextprotocol.io, *Connect to local MCP servers*](https://modelcontextprotocol.io/docs/develop/connect-local-servers),
read 2026-12-10). Settings (from the app menu, not the chat window), *Developer*, *Edit Config*
opens `claude_desktop_config.json`: `~/Library/Application Support/Claude/` on macOS,
`%APPDATA%\Claude\` on Windows, `~/.config/Claude/` on Linux.

```json
{ "mcpServers": { "keystone": {
    "command": "/path/to/keystone",
    "args": ["serve", "--stdio", "--student", "ann", "--data", "/home/you/keystone"] } } }
```

Quit and restart Desktop completely after saving.

**Check it connected:** the *Add files, connectors, and more* button at the bottom left of the
message box, *Connectors*, *Manage connectors*, then `keystone` lists its tools. Logs:
`mcp.log` and `mcp-server-keystone.log` (Keystone's stderr, with the dashboard address) in
`~/Library/Logs/Claude` (macOS), `%APPDATA%\Claude\logs` (Windows) or `~/.config/Claude/logs`
(Linux).

**Known issues:** paths must be absolute. A **custom connector** (Settings, Connectors) is not a
way to reach a local server: remote connectors connect from Anthropic's cloud, so a loopback URL
such as `http://127.0.0.1:7878/students/ann/mcp` cannot work there
([Claude help, custom connectors](https://support.claude.com/en/articles/11175166-get-started-with-custom-connectors-using-remote-mcp)).
Use this stdio config locally and the connector only for the hosted server.

### Codex CLI

Verified with 0.159.3 (`codex mcp add --help`; the config was checked by loading it with
`codex mcp get keystone`). In `~/.codex/config.toml`:

```toml
[mcp_servers.keystone]
command = "/path/to/keystone"
args = ["serve", "--stdio", "--student", "ann", "--data", "/home/you/keystone"]
default_tools_approval_mode = "approve"
```

or `codex mcp add keystone -- /path/to/keystone serve --stdio --student ann --data /home/you/keystone`
(which does not set the approval mode).

**Why `default_tools_approval_mode = "approve"`:** Codex asks for approval before Keystone's
write tools run. Interactive Codex prompts you; a headless run (`codex exec`) has nobody to ask,
so without this every such call fails with "requires approval". `approve` pre-approves this
server's tools. For one run, pass it as
`-c mcp_servers.keystone.default_tools_approval_mode="approve"` instead. 0.159.3 accepts `auto`,
`prompt`, `writes` and `approve` here. Leave it out for interactive use if you want to approve
each write yourself.

**Check it connected:** `codex mcp list` shows `keystone` as `enabled`, and `codex mcp get keystone`
shows the command and arguments Codex will run.

**Known issues:** the approval setting above (#12, finding 2).

### opencode

Verified with 2.4.6 (`opencode mcp add --help`; the file below is what `opencode mcp add` writes).
In `opencode.json` (the project) or `~/.config/opencode/opencode.json` (global, `--global`):

```json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "servers": {
      "keystone": {
        "type": "local",
        "command": ["/path/to/keystone", "serve", "--stdio", "--student", "ann", "--data", "/home/you/keystone"]
      }
    }
  }
}
```

or `opencode mcp add keystone -- /path/to/keystone serve --stdio --student ann --data /home/you/keystone`.
The older shape without `servers` (`"mcp": {"keystone": {"type": "local", ..., "enabled": true}}`),
which the verified run used, is still read: 2.4.6 normalises it to the form above
(`opencode debug config` shows the result).

**Check it connected:** `opencode debug config` shows the `keystone` entry as opencode read it;
`opencode mcp list` lists servers and their status. Then ask for `progress`.

**Remote (hosted) server.** Run `opencode mcp add keystone --url https://keystone.nryn.dev/mcp`, then `opencode mcp list && opencode mcp auth keystone` to sign in. Run them together: `auth` alone can report "MCP server not found" until opencode's background service has loaded the folder. `--standalone` always failed. This was verified with 2.5.0 on 2026-12-11.

**Known issues: opencode keeps Keystone running.** `opencode run` hands the work to opencode's
background service, which starts Keystone and keeps it alive after the run ends (#12, finding 3).
So Keystone keeps holding the store, and a separate `keystone serve` dashboard on the same data
directory gets `store_in_use`. Use the dashboard inside the stdio process (the default; tool
results link to it), as the one-process rule says. Untested ways to end it: `opencode service stop`
stops the background service, and `--standalone` runs with a private server instead of the
service.

### Gemini CLI

Untested. From the Gemini CLI MCP docs
([geminicli.com/docs/tools/mcp-server](https://geminicli.com/docs/tools/mcp-server/), last updated
2026-12-08). That page says Gemini CLI was replaced by Antigravity CLI on 2026-06-18; this config is
for Gemini CLI as documented there. In `~/.gemini/settings.json` (user) or `.gemini/settings.json`
(project):

```json
{ "mcpServers": { "keystone": {
    "command": "/path/to/keystone",
    "args": ["serve", "--stdio", "--student", "ann", "--data", "/home/you/keystone"] } } }
```

or `gemini mcp add -s user keystone /path/to/keystone serve --stdio --student ann --data /home/you/keystone`
(project scope without `-s user`).

**Check it connected:** `gemini mcp list`, or `/mcp` in a session, shows `keystone` as
`CONNECTED` with its tools.

**Known issues (from the docs):** stdio servers show as disconnected in an untrusted folder
(`gemini trust`); server names must not contain `_`.

### Cursor

Untested. From Cursor's MCP docs, which now redirect to Grok Build's
([docs.grok.com/build/agents-window/mcp](https://docs.grok.com/build/agents-window/mcp), from
`cursor.com/docs/context/mcp`, read 2026-12-10; no version shown). In `.cursor/mcp.json` (the
project) or `~/.cursor/mcp.json` (every project):

```json
{ "mcpServers": { "keystone": {
    "command": "/path/to/keystone",
    "args": ["serve", "--stdio", "--student", "ann", "--data", "/home/you/keystone"] } } }
```

**Check it connected:** the server is enabled under *Customize*; its tools are listed under
*Available Tools* in chat; the Output panel's *MCP Logs* shows the start-up and every call.

**Known issues:** hosted cloud agents do not read `~/.cursor/mcp.json`, and a local stdio server
is only for the editor on your machine.

### VS Code

Untested. From VS Code's MCP configuration reference
([code.visualstudio.com/docs/agents/reference/mcp-configuration](https://code.visualstudio.com/docs/agents/reference/mcp-configuration),
dated 2026-12-09). In `.vscode/mcp.json`:

```json
{ "servers": { "keystone": {
    "type": "stdio",
    "command": "/path/to/keystone",
    "args": ["serve", "--stdio", "--student", "ann", "--data", "/home/you/keystone"] } } }
```

The same page calls this `servers` format the editor-managed one and recommends, for new Copilot
setups, the `mcpServers` format (as in the Cursor example) in a workspace-root `.mcp.json` or
`~/.copilot/mcp-config.json`. *Chat: Open Customizations*, *MCP Servers*, *Add Server*, *Command
(stdio)* adds one through the UI.

**Check it connected:** *MCP: List Servers* shows the server and its controls. Adding a config does
not prove a session can use it: ask for `progress` and expand the tool call in the chat.

**Known issues:** expect start-up and tool approval prompts for a local server; the docs ask you
to review them as they appear.

## Remote clients (the hosted server)

Every remote client uses the same URL, `https://keystone.nryn.dev/mcp`, optionally with
`?tz=Asia/Kolkata` (or another IANA zone) to set the zone of a student created on first contact.
No client id or secret: clients register themselves (Dynamic Client Registration) and sign you in
through Keystone's page (GitHub, or an emailed code on a server with email sign-in turned
on), then its consent page. Where a client asks how
to register, pick automatic registration (DCR): Keystone's Client ID Metadata Document support is
off unless the operator lists trusted origins. The dashboard for your account is
`https://keystone.nryn.dev/`.

All of these are untested (#12 tracks them; open questions there include whether Cloudflare
challenges a connector's requests to `/mcp`).

### Claude: web, Desktop and mobile

From [Claude help, custom connectors](https://support.claude.com/en/articles/11175166-get-started-with-custom-connectors-using-remote-mcp)
(read 2026-12-10). On claude.ai: *Customize*, *Connectors*, *+ Add*, *Add custom connector*; enter
the URL, *Continue*, then sign in with OAuth (*Automatic registration (DCR)*). A connector added
on the web works in Claude Desktop and the mobile apps too, because the connection is made from
Anthropic's cloud. **The Free plan is limited to one custom connector.** On Team and Enterprise
an owner adds it under organisation settings and members connect it.

**Check it connected:** in a chat, *+*, *Connectors*, turn `keystone` on, and ask for `progress`.

### ChatGPT

From OpenAI's guide
([developers.openai.com, *Add custom MCP server*](https://developers.openai.com/api/docs/guides/custom-mcp-server),
read 2026-12-10, no date shown). On the web: *Plugins*, *+*, *Add custom MCP server*; name it,
enter the URL under *Connection*, choose *OAuth*, confirm the risk warning, *Create as a plugin*,
then install it.

**Check it connected:** type `@` in a prompt, pick the plugin, ask for `progress`, and expand the
tool call to see its input and output.

**Known issue: Dynamic Client Registration fails (2026-12-10; investigated 2026-12-11, #78).**
- **Symptom.** With *Registration method* set to *Dynamic Client Registration (DCR)*, *Create*
  fails with "Some app settings were rejected. Check the server URL or tunnel ID, icon, and
  authentication settings".
- **Where it fails.** ChatGPT reads Keystone's metadata correctly: the advanced settings show
  every endpoint, including the Registration URL. But it never calls `/oauth/register`; the
  server logs show only metadata reads. So the refusal happens inside ChatGPT, not at Keystone.
- **What was checked (2026-12-11, #78).** Both metadata documents were captured from a local
  public-mode server (`examples/public_demo.rs`) and from the hosted server (identical shape),
  then compared field by field with: OpenAI's [custom MCP server guide](https://developers.openai.com/api/docs/guides/custom-mcp-server)
  and [plugins authentication guide](https://developers.openai.com/plugins/build/auth)
  (accessed 2026-12-11), the [MCP authorization spec, revision 2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization)
  and its [client registration page](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization/client-registration)
  (DCR is deprecated there in favour of CIMD, retained for compatibility), the 2025-11-25
  revision's registration priority order, and ChatGPT's own client document at
  `https://chatgpt.com/oauth/client.json` (accessed 2026-12-11: it declares
  `token_endpoint_auth_method` `private_key_jwt`, `token_endpoint_auth_methods_supported`
  `["none", "private_key_jwt"]`, `token_endpoint_auth_signing_alg` `RS256`, `jwks_uri` `https://chatgpt.com/oauth/jwks.json`).

  | Requirement (source) | Keystone | Verdict |
  |---|---|---|
  | `registration_endpoint` advertised when DCR is supported (OpenAI auth guide) | `https://HOST/oauth/register`, and DCR works (claude.ai, opencode) | OK |
  | `token_endpoint_auth_methods_supported` lists the methods the token endpoint accepts (OpenAI auth guide) | `["none"]`, and the token endpoint accepts only public clients | Correct as-is; no doc requires listing `private_key_jwt` — advertising it without verification would be false |
  | `code_challenge_methods_supported` must include `S256` (OpenAI auth guide; MCP spec refuses to proceed without it) | `["S256"]`, and PKCE S256 is enforced | OK |
  | `grant_types_supported` / `response_types_supported` match the implemented flows (RFC 8414) | `["authorization_code", "refresh_token"]` / `["code"]`, response mode `query` | OK |
  | Scopes: PRM `scopes_supported` is the resource's scopes; `offline_access` belongs in AS metadata, not PRM (MCP 2026-07-28) | PRM `["keystone"]`; AS `["keystone", "offline_access"]`; the 401 challenge sends `scope="keystone"` | OK |
  | Resource identifier consistency: PRM `resource`, `authorization_servers`, AS `issuer`, and the `iss` returned on authorization responses are one value (OpenAI auth guide, RFC 9207) | `resource` `https://HOST/mcp`, issuer and `authorization_servers` `https://HOST`, `iss` returned on success and error redirects, `authorization_response_iss_parameter_supported: true` | OK |
  | `revocation_endpoint` and its auth methods match the implementation (RFC 7009) | Advertised, methods `["none"]`; revocation takes token + `client_id`, no secret | OK |
  | PRM fields `resource`, `authorization_servers`, `scopes_supported`, `bearer_methods_supported` (RFC 9728; OpenAI example) | All present (`bearer_methods_supported: ["header"]`), plus `resource_name` | OK |
  | `GET /mcp` unauthenticated gets the `resource_metadata` challenge (MCP spec discovery) | 401 with `resource_metadata="https://HOST/.well-known/oauth-protected-resource/mcp"`, `scope="keystone"` | OK |
  | `/.well-known/openid-configuration` must not serve a half-OIDC document (a non-OP answering it with OAuth metadata fails validation; reported live by another MCP server, tend #812, 2026-12-07) | 404 JSON; Keystone is not an OpenID provider | OK |
  | Pushed authorization requests (PAR) | No current OpenAI or MCP document requires PAR for connector creation; not implemented and not advertised | Not applicable |
  | `client_id_metadata_document_supported` (MCP client-registration priority: CIMD before DCR) | `false` on the hosted server at the time of investigation, before the ChatGPT origin was configured. Since #78 step 1b the fetch accepts a document when `none` is among its *effective* methods (the plural `token_endpoint_auth_methods_supported` when present, authoritative over the singular preference; else the singular `token_endpoint_auth_method`; else default `none`), so ChatGPT's document — singular `private_key_jwt`, plural `["none", "private_key_jwt"]` — is accepted as a public client and signs in with `none` + PKCE. `private_key_jwt` *verification* is still not implemented (step 3 below) | The production deploy enables CIMD for the ChatGPT OAuth prefix. Live ChatGPT verification is pending |

- **Conclusion.** No metadata field is wrong or missing relative to what Keystone implements,
  so there is no metadata-only fix to make: every value above already matches the implemented
  behaviour, and adding `private_key_jwt` (or CIMD) to the metadata without implementing it
  would advertise a flow that then fails at the token endpoint. The most plausible remaining
  cause is the CIMD row: OpenAI's docs say ChatGPT prioritises CIMD when the authorization
  server advertises it, supports `none` and `private_key_jwt` for CIMD clients, and selects
  the token auth method from the intersection of the server's methods and its document's
  methods (the SEP-3149 transition). A second MCP server (tend, December 2026) hit the
  identical symptom — metadata reads only, never `/oauth/register` — and reports fixing it
  live by implementing CIMD with `private_key_jwt` verification (tend PRs
  [#812](https://github.com/Open330/tend/pull/812) and [#813](https://github.com/Open330/tend/pull/813));
  tend bundled several changes, so that attribution is corroboration, not proof. Whether
  ChatGPT's Create-time validation rejects a DCR-only server, or requires `private_key_jwt`
  specifically, cannot be settled from the documents alone; it needs the live retest below.
- **Scoped fix plan (step 1b implemented in #78; the rest is owner/operator action).**
  1. *Step 1b — done in #78 (plural-`none` acceptance, no JWT verification):* the CIMD
     fetch parses `token_endpoint_auth_methods_supported` and accepts the document as a
     public client when `none` is among its *effective* methods — the plural list when
     present (authoritative over the singular preference; an empty plural, or one without
     `none`, is rejected even if the singular says `none`), else the singular
     `token_endpoint_auth_method`, else the default `none`. The client is registered with
     method `none`, the AS metadata still advertises only `["none"]` (the server selects
     `none` from the intersection), and PKCE is unchanged. Unit tests pin the method
     matrix, and an integration test drives a ChatGPT-shaped document (singular
     `private_key_jwt` + plural `["none", "private_key_jwt"]` + `jwks_uri`) through
     authorize and token exchange as a public client.
  2. *Hosted verification:* after the production workflow deploys with
     `--cimd-origin https://chatgpt.com/oauth/`, retry *Create* choosing CIMD registration. With step 1b, ChatGPT's plain
     `client.json` URL is fetchable as-is (no `?token_endpoint_auth_method=none`
     variant needed, though that would also be accepted). If ChatGPT negotiates
     `none` — as OpenAI's intersection rule predicts when the server advertises only
     `none` — it should connect with no further work. If *Create* still rejects, or
     the logs show ChatGPT presenting only a `private_key_jwt` flow, step 3 is required.
  3. *Implement `private_key_jwt` for CIMD clients (fallback/hardening if step 2
     fails):* parse the document's singular and plural auth methods, `jwks_uri` and
     signing alg; fetch the JWKS under the existing CIMD SSRF rules (trusted prefix,
     https, timeouts, size cap, no off-origin redirect, bounded cache TTL,
     rate-limited refetch on an unknown `kid`); verify the assertion with an alg
     allowlist of **`RS256` only** — ChatGPT's document declares the singular field
     `token_endpoint_auth_signing_alg: "RS256"` (fetched 2026-12-11; it publishes no
     plural alg-values field), so no other alg is accepted unless the document
     changes to declare one (the revisit trigger) — never `none`, never HMAC, never an
     embedded `jwk` header, and the JWKS key selected by `kid` must have `kty`
     matching the alg (`RS256` → `RSA`): a key of another type never verifies even if
     the `kid` matches (key-type confusion guard). Also check `iss` = `sub` =
     `client_id`, `aud` the token endpoint or the issuer, `exp` required and at most
     an hour ahead, `nbf` with a small clock skew, and a single-use `jti` replay
     cache kept until `exp` plus skew. Accept the client from the assertion at the
     token endpoint, keep codes and refresh tokens bound to the signing client (a
     document that later drops `private_key_jwt` must stop working for grants made
     to it), and advertise `private_key_jwt` plus
     `token_endpoint_auth_signing_alg_values_supported` only when CIMD is configured;
     DCR stays `none`-only unless registration-time `jwks_uri` support is also built.
     Effort/risk: a medium change — new signature-verification code (dependency choice
     needs approval: `ring` is already in the tree transitively, a JWT crate is not),
     with alg-confusion, replay, key-rotation and SSRF edges, all needing negative
     tests. Benefit: ChatGPT connects automatically, with no manual client to register
     or expire. Until step 2 is live-verified, the workaround below stays.

**Workaround (still needed until the CIMD work above is implemented and live-verified):
register the client yourself.** Run this once. It prints a `client_id`:

```sh
curl -s -X POST https://keystone.nryn.dev/oauth/register -H 'content-type: application/json' \
  -d '{"client_name":"ChatGPT","redirect_uris":["https://chatgpt.com/connector_platform_oauth_redirect"],"token_endpoint_auth_method":"none","grant_types":["authorization_code","refresh_token"],"response_types":["code"]}'
```

Then, in *OAuth advanced settings*:
1. Set *Registration method* to *User-Defined OAuth Client*.
2. Paste the `client_id`. Leave the secret empty, and set *Token endpoint auth method* to `none`.
3. Keep the default scope `keystone`.
4. *Create*, then *Connect*, within an hour. Keystone removes a registered client that has never
   been used after an hour; once you have signed in, it is kept.

The callback ChatGPT shows, `https://chatgpt.com/connector_platform_oauth_redirect`, must match
the one registered.

**Confirmations on reads: annotations shipped (#78), live recheck pending.** ChatGPT
treats every tool without a `readOnlyHint` annotation as a write (OpenAI's guide says it
"respect[s] the `readOnlyHint` tool annotation" and that tools without it are treated as
write actions), and Keystone's tools carried no annotations, so ChatGPT asked for
confirmation on reads too. Every tool now declares explicit annotations (the audited set
is in [mcp.md](mcp.md#tools)): `progress`, `at_risk`, `why`, `recall`, `get_question`,
`list_subjects` and `help` are read-only; `next_to_study` and `due_for_review` are not,
because they can apply due reviews. ChatGPT should therefore run the read-only tools
without asking and still ask before writes — but that has **not yet been rechecked in
ChatGPT itself**: the owner check is to run `progress` in a fresh ChatGPT conversation on
the hosted server and confirm no confirmation is requested (#78).

### Gemini app

From [Gemini Apps Help, custom apps](https://support.google.com/gemini/answer/17209137?hl=en)
(read 2026-12-10). **US only, 18 or over, personal Google accounts only** (not work or school),
English only, and History must be on. On a computer at gemini.google.com: *Settings*, *Connected
Apps* (or *Personal Intelligence*, *Connected Apps*), *Custom apps*, *Add a custom app*; enter the
URL, *Next*, and sign in. It can be added only on the web; once added it also works in the mobile
app.

**Check it connected:** type `@`, pick the app, ask for `progress`. Gemini asks you to confirm
write actions.

**Status: parked (2026-12-10).**
- **What works:** Gemini registers, signs in, initializes, lists the tools and ends its session, and every request succeeds.
- **What fails:** it then reports "We had trouble connecting to this server", without detail.
- **Fixes already made for it:**
  - up to 20 redirect URIs;
  - a forwarding page after consent;
  - no SSE priming event;
  - tool schemas in Gemini's JSON Schema subset;
  - a token-less session DELETE.
- **What's left:** bisecting the tool list. See #12.

### Grok

From the [Grok connectors docs](https://docs.grok.com/grok/connectors) (read 2026-12-10, no date
shown): [grok.com/connectors](https://grok.com/connectors), *New Connector*, *Custom*; enter the
URL and complete the sign-in. Grok lists the server's tools.

**Check it connected:** ask for `progress` in a chat. The docs give no other check.

### Claude Code, Codex CLI and Cursor

Claude Code 2.1.241 (`claude mcp add --help`, `claude mcp login --help`):

```sh
claude mcp add --transport http keystone https://keystone.nryn.dev/mcp
claude mcp login keystone      # or /mcp inside a session; --no-browser over SSH
```

Codex CLI 0.159.3 (`codex mcp add --help`, `codex mcp login --help`):

```sh
codex mcp add keystone --url https://keystone.nryn.dev/mcp
codex mcp login keystone       # --no-browser over SSH
```

which writes `[mcp_servers.keystone]` with `url = "https://keystone.nryn.dev/mcp"`; the approval
note under the local Codex config applies here too.

Cursor (docs as above): `{ "mcpServers": { "keystone": { "url": "https://keystone.nryn.dev/mcp" } } }`
in `mcp.json`; without static credentials it registers itself (DCR with PKCE).

## Your first session

Adapted from the prompt of the 2026-12-10 run. Paste a chapter of your own (a page or two of notes
works) and send these one at a time, or all at once:

1. "Use the Keystone tools only. Add this chapter as material, id `ch1`, with the text as its
   source." (then paste the chapter)
2. "Extract the concepts from the chapter and add them with their prerequisites exactly as the
   chapter states them, linked to `ch1`. Use short lowercase ids."
3. "Add a multiple-choice or numeric question for three of the concepts."
4. "Ask me those questions one at a time and submit my answers."
5. "What should I study next, and why?" (`next_to_study`)
6. "Why is `<a concept>` not mastered yet?" (`why`)
7. "What is at risk?" (`at_risk`), then "Summarise my progress." (`progress`)

Open the dashboard link from a tool result (or the address on stderr) beside the chat: it updates
as you answer. Mastery needs evidence on **3 distinct days**, so no concept is mastered in one
session, and a wrong answer on a concept that is only `seen` is recorded but makes nothing slip
(slips apply to practising and mastered concepts; #12, finding 1). To see slips and at-risk dependents at once,
open a store with history: a copy of `samples/algebra.rl`, or one made with `keystone simulate`
(README).
