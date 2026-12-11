/**
 * The connect guides, one per client. Steps, statuses and checks mirror docs/clients.md
 * (the #12 matrix): clients.test.ts fails if a card's status or its check string drifts
 * from that file. Statuses are never rounded up: "connected" means the client signed in
 * and called tools but the full scripted session has not been run; "parked" means it
 * currently cannot connect.
 */

export const HOSTED_URL = "https://keystone.nryn.dev/mcp";

export type ClientStatus = "verified" | "connected" | "untested" | "parked" | "local";

export interface ClientGuide {
  id: string;
  name: string;
  /** Where the client runs / the transport, in plain words. */
  where: string;
  status: ClientStatus;
  /** The run or plan note behind the status, with its date. */
  note: string;
  steps: string[];
  /** What to check, and how the check reads in docs/clients.md. */
  check: string;
  /** The copyable command, config snippet, or URL for this card. */
  copyText: string;
  copyLabel: string;
  /** Screenshot or clip slot label for this guide. */
  media: string;
}

const STDIO_COMMAND =
  "/path/to/keystone serve --stdio --student ann --data /home/you/keystone";

export const CLIENTS: ClientGuide[] = [
  {
    id: "claude",
    name: "Claude",
    where: "On the web, in Desktop and mobile apps, over a remote connector",
    status: "connected",
    note: "Connected on 2026-12-10 (claude.ai: signed in with GitHub and called tools). The free plan allows one custom connector.",
    steps: [
      "On claude.ai choose Customize, then Connectors, then + Add and Add custom connector.",
      "Enter the hosted URL below, choose Continue, and sign in with automatic registration.",
      "A connector added on the web also works in the Desktop and mobile apps, because the connection is made from Anthropic's cloud.",
      "On your own machine, Claude Desktop can instead run Keystone locally over stdio (untested): put the run-it-yourself command (below) in claude_desktop_config.json — ~/Library/Application Support/Claude/ on macOS, %APPDATA%\\Claude\\ on Windows, ~/.config/Claude/ on Linux — then quit and restart Desktop completely. A custom connector cannot reach a local server."
    ],
    check: "In a chat choose +, then Connectors, turn keystone on, and ask for `progress`.",
    copyText: HOSTED_URL,
    copyLabel: "Copy the hosted MCP URL",
    media: "connect-claude-web-01"
  },
  {
    id: "chatgpt",
    name: "ChatGPT",
    where: "On the web, over a remote connector (Plugins)",
    status: "connected",
    note: "Connected on the web on 2026-12-10, using a client you register yourself: dynamic registration currently fails inside ChatGPT (see the help page).",
    steps: [
      "On the web choose Plugins, then +, then Add custom MCP server.",
      "Name it, enter the hosted URL below under Connection, choose OAuth, confirm the risk warning, then Create as a plugin and install it.",
      "If creating fails, register the client yourself once (the command is on the help page), then in OAuth advanced settings choose User-Defined OAuth Client, paste the client_id, leave the secret empty, and keep the scope keystone."
    ],
    check: "In a fresh chat, select the plugin with `@` and ask it to run the `progress` tool. With the Allow low-risk tools permission, `progress` ran without a tool confirmation on the hosted server on 2026-12-11.",
    copyText: HOSTED_URL,
    copyLabel: "Copy the hosted MCP URL",
    media: "connect-chatgpt-01"
  },
  {
    id: "gemini",
    name: "Gemini",
    where: "On the web and in the mobile app, over a remote connector (Connected Apps)",
    status: "parked",
    note: "Parked on 2026-12-10: Gemini signs in and lists the tools, then reports it cannot connect; every request succeeds, and #12 tracks this. As of December 2026 Gemini custom apps are US only, for ages 18 and over, on personal Google accounts, in English only, with History on.",
    steps: [
      "On a computer at gemini.google.com choose Settings, then Connected Apps (or Personal Intelligence, Connected Apps), then Custom apps and Add a custom app.",
      "Enter the hosted URL below, choose Next, and sign in.",
      "It can be added only on the web; once added it also works in the mobile app."
    ],
    check: "Type @, pick the app, ask for `progress`. Gemini asks you to confirm write actions.",
    copyText: HOSTED_URL,
    copyLabel: "Copy the hosted MCP URL",
    media: "connect-gemini-01"
  },
  {
    id: "grok",
    name: "Grok",
    where: "On the web, over a remote connector",
    status: "connected",
    note: "Connected on 2026-12-10: signed in with GitHub and the tools were listed.",
    steps: [
      "Go to grok.com/connectors, choose New Connector, then Custom.",
      "Enter the hosted URL below and complete the sign-in. Grok lists the server's tools."
    ],
    check: "Ask for `progress` in a chat.",
    copyText: HOSTED_URL,
    copyLabel: "Copy the hosted MCP URL",
    media: "connect-grok-01"
  },
  {
    id: "claude-code",
    name: "Claude Code",
    where: "In a terminal, running Keystone locally over stdio",
    status: "verified",
    note: "Verified with Claude Code 2.1.241 on 2026-12-10: a full study session with no tool errors.",
    steps: [
      "Run the command below. It saves the server as local by default; --scope user or project saves it elsewhere."
    ],
    check: "`claude mcp list` health-checks configured servers and `claude mcp get keystone` shows one; inside a session, /mcp lists it with its tools.",
    copyText: `claude mcp add keystone -- ${STDIO_COMMAND}`,
    copyLabel: "Copy the Claude Code command",
    media: "connect-claude-code-01"
  },
  {
    id: "codex",
    name: "Codex",
    where: "In a terminal, running Keystone locally over stdio",
    status: "verified",
    note: "Verified with Codex CLI 0.159.3 on 2026-12-10: a full study session with no tool errors. The approval setting below lets its write tools run without asking.",
    steps: [
      "Add the command below to ~/.codex/config.toml, or run: codex mcp add keystone -- " + STDIO_COMMAND + " (which does not set the approval mode)."
    ],
    check: "`codex mcp list` shows keystone as enabled, and `codex mcp get keystone` shows the command and arguments Codex will run.",
    copyText: `[mcp_servers.keystone]\ncommand = "/path/to/keystone"\nargs = ["serve", "--stdio", "--student", "ann", "--data", "/home/you/keystone"]\ndefault_tools_approval_mode = "approve"`,
    copyLabel: "Copy the Codex config",
    media: "connect-codex-01"
  },
  {
    id: "opencode",
    name: "opencode",
    where: "In a terminal, locally over stdio or against the hosted server",
    status: "verified",
    note: "Verified with 2.4.6 over stdio (2026-12-10); connected against the hosted server with 2.5.0 (2026-12-11).",
    steps: [
      "Run the command below (add --global to save it in your user config instead of the project).",
      "For the hosted server instead: opencode mcp add keystone --url " + HOSTED_URL + ", then run opencode mcp list and opencode mcp auth keystone together to sign in."
    ],
    check: "`opencode debug config` shows the keystone entry as opencode read it; `opencode mcp list` lists the server and its status. Then ask for progress.",
    copyText: `opencode mcp add keystone -- ${STDIO_COMMAND}`,
    copyLabel: "Copy the opencode command",
    media: "connect-opencode-01"
  },
  {
    id: "gemini-cli",
    name: "Gemini CLI",
    where: "In a terminal, running Keystone locally over stdio",
    status: "untested",
    note: "Untested. From the Gemini CLI MCP docs (last updated 2026-12-08), which say Gemini CLI was replaced by Antigravity CLI on 2026-06-18.",
    steps: [
      "Run the command below for your user settings (leave out -s user for the current project), or put the same server in ~/.gemini/settings.json."
    ],
    check: "`gemini mcp list`, or /mcp in a session, shows keystone as CONNECTED with its tools.",
    copyText: `gemini mcp add -s user keystone ${STDIO_COMMAND}`,
    copyLabel: "Copy the Gemini CLI command",
    media: "connect-gemini-cli-01"
  },
  {
    id: "cursor",
    name: "Cursor",
    where: "In the Cursor editor, running Keystone locally over stdio",
    status: "untested",
    note: "Untested. From Cursor's MCP docs (read 2026-12-10).",
    steps: [
      "Save the config below as .cursor/mcp.json in your project, or ~/.cursor/mcp.json for every project."
    ],
    check: "The server is enabled under Customize; its tools are listed under Available Tools in chat; the Output panel's MCP Logs show the start-up and every call.",
    copyText: `{ "mcpServers": { "keystone": {\n    "command": "/path/to/keystone",\n    "args": ["serve", "--stdio", "--student", "ann", "--data", "/home/you/keystone"] } } }`,
    copyLabel: "Copy the Cursor config",
    media: "connect-cursor-01"
  },
  {
    id: "vscode",
    name: "VS Code",
    where: "In the VS Code editor, running Keystone locally over stdio",
    status: "untested",
    note: "Untested. From VS Code's MCP configuration reference (2026-12-09).",
    steps: [
      "Save the config below as .vscode/mcp.json, or use Chat: Open Customizations, MCP Servers, Add Server, Command (stdio)."
    ],
    check: "MCP: List Servers shows the server and its controls. Adding a config does not prove a session can use it: ask for progress and expand the tool call in the chat.",
    copyText: `{ "servers": { "keystone": {\n    "type": "stdio",\n    "command": "/path/to/keystone",\n    "args": ["serve", "--stdio", "--student", "ann", "--data", "/home/you/keystone"] } } }`,
    copyLabel: "Copy the VS Code config",
    media: "connect-vscode-01"
  },
  {
    id: "self-hosted",
    name: "Run it yourself",
    where: "On your own machine, over stdio or loopback HTTP",
    status: "local",
    note: "No account: the client starts Keystone on your machine, and your data stays in your data directory.",
    steps: [
      "Build Keystone (the repository's setup section), then point any stdio client at the command below. Use absolute paths: clients start the server from a working directory you do not choose.",
      "For several local students over HTTP instead, point clients at http://127.0.0.1:7878/students/ann/mcp (loopback only). One Keystone process holds a student's store at a time.",
      "Add --embedder bge for meaning-based recall (it downloads about 128 MB once), or --no-dashboard to run without the dashboard."
    ],
    check: "Ask the chat for progress. The command every stdio client runs is: " + STDIO_COMMAND + ".",
    copyText: STDIO_COMMAND,
    copyLabel: "Copy the serve command",
    media: "connect-self-hosted-01"
  }
];
