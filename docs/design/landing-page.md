# Landing page design guidelines

The brief for building Keystone's public site: the landing page at `/` for signed-out visitors,
plus `/help` and `/privacy`. Task: [#46](https://github.com/nrynss/keystone/issues/46). Read this
whole file before writing any code. If something here conflicts with the issue, this file wins on
design and the issue wins on scope.

## 1. What the page is for

Keystone is a study guide that lives inside an AI chat. A student pastes a chapter, and Keystone
turns it into a graph of concepts, prerequisites, questions and evidence. It then says what to
study next, and why. The page has to make that clear fast, then get each kind of visitor where
they are going.

| Visitor | Arrives from | Wants | Success |
|---|---|---|---|
| Hackathon judge | Devpost, README | To understand it in a minute and see it working | Watches the hero clip, scrolls to "How it works" |
| Student or teacher | A shared link | To connect it to the AI they already use | Copies the MCP URL and finishes a connect guide |
| Developer | GitHub, the Relate community | How it's built, and to run it themselves | Reaches "How it works", the tool reference or self-hosting |

Everything on the page serves one of these three people. If a section serves none of them, cut it.

## 2. Principles

1. **Show, don't claim.** Every capability on the page has a clip, a screenshot, a live graph or a
   query next to it. Use no adjectives like "powerful", "seamless", "revolutionary" or
   "AI-powered".
2. **Honest status.** Claim a client works only if `docs/clients.md` marks it verified. Show
   untested clients as untested, and unavailable ones as unavailable, with the reason (plan,
   region). Never round up.
3. **The same product.** The landing page is the dashboard's front room, not a separate marketing
   site. It uses the same tokens, the same brand mark, the same status colours and the same
   components where they exist. A visitor who signs in should feel no seam.
4. **Calm and studious.** Warm paper and ink, generous whitespace, one accent. The feel is a
   well-made textbook, not a startup launch page. No gradients, glassmorphism, glow, parallax or
   stock illustration.
5. **The graph is the motif.** Keystone's idea is the arch: concepts rest on prerequisites, and
   the keystone holds them up. Use the real concept graph (`ConceptGraph.svelte`, fed by the
   sample guide) as the hero visual, not a drawing of one.

## 3. Hard constraints

These are not style preferences. Review and CI enforce them.

- **Stack.**
  - Build the pages in the existing SvelteKit app in `web/`, under `web/src/routes/(public)/` or an
    equivalent group.
  - Prerender them: they're static.
  - Add no new runtime dependencies without a reason in the PR description.
- **Tokens only.**
  - Colours come from the role variables in `web/src/app.css` (`--ground`, `--surface`,
    `--raised`, `--sunken`, `--line`, `--line-soft`, `--text`, `--dim`, `--faint`, `--accent`,
    `--accent-soft`, `--on-accent`, `--ok*`, `--warn*`, `--stop*`). Write no literal colours in
    components.
  - If a new role is truly needed, add it to all four theme blocks in `app.css`, and to the contrast
    test in `src/lib/theme.test.ts`, which must keep passing.
- **Both themes.**
  - Every section must work in light, dark and system mode, through the existing `ThemeSwitch`.
  - Screenshots and clips need a light and a dark variant, or must read well on both grounds (see
    section 8).
- **Fonts.** Use only the system stacks `--font-ui` and `--font-numeric`. No web fonts and no font
  CDN.
- **No third parties at load.** That means:
  - no analytics, trackers, pixels or chat widgets;
  - no external scripts, styles or images.

  The one exception is YouTube, and only click-to-load: the page shows a poster with a play
  button, and only a click inserts the `youtube-nocookie.com` iframe. The page keeps
  `<meta name="referrer" content="same-origin">`: no referrer to YouTube or any other site
  (`no-referrer` would also strip the `Origin` of Keystone's own form posts, see
  `dashboard::referrer_policy`).
- **Public and safe.**
  - The public pages reveal nothing about accounts or students, and make no API call that needs
    sign-in.
  - Signed-in visitors at `/` still get their dashboard. The routing decision lives in
    `is_page_route` (`src/dashboard/mod.rs`).
  - Local and self-hosted (non-public) mode keeps today's behaviour.
- **Binary size.**
  - Everything in `web/build` is embedded in the Keystone binary. Total media under
    `web/static/media/` must stay at or under **25 MB**.
  - Each clip must be at or under **3 MB**.
  - The full demo video goes on YouTube, never in the binary.

## 4. Information architecture

### Routes
| Route | Who sees it | Content |
|---|---|---|
| `/` signed out | Anyone | The landing page (section 5) |
| `/` signed in | The student | Their dashboard, unchanged |
| `/help` | Anyone | Help and FAQ, connect troubleshooting, tool reference |
| `/privacy` | Anyone | What is stored, retention, deletion (content from T7.4, #32) |

### Header (all public pages)
- **Left:** the brand mark and "Keystone", linking to `/`.
- **Centre, at 768px and wider:** anchor links for How it works, Connect, Help, and GitHub.
- **Right:** the `ThemeSwitch`, then a **Sign in** button (or **Dashboard** when signed in).
- **Below 768px:** the anchor links go into a disclosure menu, a `<details>` element, not a
  JavaScript drawer.

### Footer (all public pages)
- Repository, Relate, the hackathon entry, `/privacy`, `/help`, the version from `/healthz`, and
  the licence.
- One line: "Built on Relate, an embedded graph database."

## 5. The landing page, section by section

The order is fixed. Each section is a `<section>` with an `id` for anchor links and a single `h2`.

### 5.1 Hero
- **Headline (h1):** one line saying what it does for the student, for example "Your study guide,
  inside the AI you already use." Draft alternatives in the PR; the owner picks.
- **Subhead:** at most two sentences, covering paste a chapter, the concept graph, and what to
  study next and why.
- **Primary call to action:** "Connect to your AI" (scrolls to Connect).
- **Secondary call to action:** "Watch the 2-minute demo" (the click-to-load YouTube poster).
- **Tertiary:** a text link, "Sign in to your dashboard".
- **Visual:** the live `ConceptGraph` rendered from the sample guide's data, a fixture built at
  build time with no API call. It's static and non-interactive on phones, and hover and click
  show a concept's status on desktop.
  - **Reduced motion:** with `prefers-reduced-motion`, no animated layout.
  - **Fallback:** if the graph would be unreadable below 480px, show a screenshot instead.

### 5.2 What it is
Three short columns, one per idea:
- the chapter becomes a concept graph;
- answers become evidence;
- "what next" with reasons.

Each column has a 1–3 MB clip or a screenshot, and two or three sentences. Stack to one column
below 768px.

### 5.3 A study session, step by step
A numbered walkthrough of a real session, in the order a student meets it:
1. paste a chapter;
2. concepts and prerequisites appear;
3. answer questions;
4. a concept is held back, and the gate checklist says why;
5. a slip on a prerequisite turns mastered dependents red;
6. "what next?" matches the dashboard.

Each step is a figure: a clip or screenshot, a caption, and the actual tool name in
`--font-numeric`.
- **Step 5:** a slip needs a practised or mastered concept, and mastery needs answers on 3
  separate days, so record this step from the simulated sample guide (`samples/algebra.rl`), not a
  fresh session. Say so in the caption: "from a guide with three weeks of history".

### 5.4 Connect
- **The URL:** the MCP URL in a copy field: read-only input, a **Copy** button, and
  "Copied" announced through `aria-live="polite"`.
- **The client cards:** a grid of client cards, three columns on desktop, one on a phone.
  - **Contents:** client name, logo (see section 8), status pill, where it runs (web, desktop,
    mobile, terminal), plan notes, and "Set up" expanding to the steps.
  - **Steps:** each card's steps come from `docs/clients.md`. Don't write them twice; render that
    file's sections at build time, or keep one shared data file both use. A test fails if the two
    disagree.
  - **Status pill:** **Verified** (`--ok`), **Untested** (`--dim` on `--raised`), or **Not
    available** (`--faint`, with the reason). Reuse the `StatusBadge` pill shape. Never use
    `--stop` here: "not available on your plan" is not an error.
  - **Order:**
    1. Claude (web, Desktop and mobile);
    2. ChatGPT;
    3. Gemini;
    4. Grok;
    5. Claude Code;
    6. Codex;
    7. opencode;
    8. Gemini CLI;
    9. Cursor;
    10. VS Code;
    11. Run it yourself (stdio).

### 5.5 Your dashboard
A tour of the dashboard with 3–4 screenshots in light and dark:
- study panels;
- the live graph;
- show-the-query;
- export.

One sentence each. End with the Sign in call to action.

### 5.6 How it works
- **The store:** one Relate graph file per student. Show the schema diagram, nodes and edges from
  `docs/graph-model.md`, as an SVG that uses tokens.
- **The queries:** two or three of the named Cypher queries, shown in `--font-numeric` on
  `--sunken` with the syntax kept plain (no colour theme), and a sentence on why a graph fits:
  walking prerequisites, finding load-bearing concepts.
- **Links** to `docs/graph-model.md`, `docs/mcp.md` and the repository.

### 5.7 Tools
A compact reference of every MCP tool: name, one-line purpose, and one example of what a student
might say.
- **Source:** generate it from the server's tool list. A test fails if a tool is missing or extra.
- **Placement:** full details live on `/help#tools`. Here, show the table collapsed after the first
  six rows, with a "Show all" disclosure.

### 5.8 Privacy in one paragraph
What is stored, where, and how to delete it, in plain words, linking to `/privacy`. No legalese on
the landing page.

### 5.9 Final call to action
Repeat the Connect call to action and the demo link, then the footer.

## 6. Layout and spacing

- **Widths:** content is at most `72rem`, the same as the dashboard's `main`; prose blocks are at
  most `42rem`. The hero can run edge to edge on `--surface`; everything else sits on `--ground`.
- **Spacing:** a 4px base. Use `0.25rem`, `0.5rem`, `0.75rem`, `1rem`, `1.5rem`, `2rem`, `3rem`,
  `4rem` and `6rem`. Put `6rem` between sections on desktop and `3rem` on phones. Use no other
  values.
- **Breakpoints:** 480px, 768px and 1200px. Design mobile first, and test at 360px.
- **Panels:** `--surface` with a `1px solid var(--line)` border and `--radius-panel`. Controls use
  `--radius-control`. No shadows, except one very soft elevation on the hero graph panel at most.
- **Alignment:** left-aligned text everywhere except the hero headline and the final call to
  action, which may be centred.

## 7. Typography

- **Base:** body text is 15px with line-height 1.5, as in `app.css`. Landing prose may use 17px
  (`1.125rem` relative to 15px is fine) for reading comfort.
- **Scale:**

  | Element | Size | Weight |
  |---|---|---|
  | h1 | `clamp(2rem, 1.2rem + 3vw, 3.25rem)` | 650 |
  | h2 | `clamp(1.5rem, 1.1rem + 1.5vw, 2rem)` | 650 |
  | h3 | `1.2rem` | 600 |
  | Small text | `0.85rem` | — |

  Line-height is 1.25 for headings.
- **Code:** tool names, queries, URLs, ids and numbers use `--font-numeric` (the `.num` class).
- **Case:** sentence case everywhere, including buttons and headings. No all-caps except the tiny
  eyebrow labels, which have letter-spacing of `0.06em`.

## 8. Media

### Screenshots
- **Format:** capture at 2x and ship as AVIF with a WebP fallback, using `<picture>`, at 1600px
  wide at most.
- **Layout:** always set `width` and `height` so the layout doesn't shift.
- **Themes:** ship both a light and a dark variant, chosen with `<picture>` and
  `prefers-color-scheme`. Where that's impractical, use the light capture framed on `--surface`
  with a `--line` border.

### Clips
- **Format:**
  - H.264 MP4, plus an optional AV1/WebM first source;
  - 1280×800 (16:10);
  - 30 fps;
  - at most 20 seconds and at most 3 MB;
  - no audio track.
- **Playback:** `muted loop playsinline preload="none"`, with a `poster`. Play only when scrolled
  into view (IntersectionObserver), and pause when out of view.
- **Reduced motion:** with `prefers-reduced-motion: reduce`, never autoplay. Show the poster with a
  play button.
- **Description:** each clip has a caption and a text alternative for what it shows.

### The demo video
YouTube, click-to-load, `youtube-nocookie.com`, with a poster from `web/static/media/`.

### Naming
`web/static/media/<section>-<client|topic>-<step>[-dark].<ext>`, for example
`connect-claude-web-01.mp4` or `session-gate-why-dark.avif`.

### Recording
Raw takes go in `~/work/demo-shoot/keystone/`; only final cuts go in the repo.
- **Window:** a clean browser profile, the window at 1280×800, 100% zoom, no bookmarks bar, no
  extensions visible.
- **Data:** use the sample guide or a fresh demo student. Never show a real email address, account
  name or avatar; blur any that slip in.
- **Themes:** record each scene once in light and once in dark, if the client supports both.

### Client logos
Use them only as each vendor's brand guidelines allow: monochrome, at the same height as the card
title, and linking to the vendor's own page. If the guidelines are unclear, use the product name as
text instead. The logos never suggest endorsement.

### The favicon
`web/static/favicon.svg` must be the brand mark from `+layout.svelte` (the arch path) in the
accent colour, with a `prefers-color-scheme` media query inside the SVG for dark mode. The current
file is a placeholder from the CI work and is off-brand; replace it as part of this task.

## 9. Words

- **Voice:** second person, present tense, short sentences, and plain words a 15-year-old knows.
- **Names:** name things exactly as their makers do: Claude, Claude Code, ChatGPT, Codex, Gemini,
  Gemini CLI, Grok, opencode, Cursor, VS Code, Relate, MCP.
- **Explain once:** spell out MCP on first use ("Model Context Protocol, the standard AI apps use
  to connect to tools").
- **Claims:**
  - Numbers on the page must be real and sourced: test counts, timings, sizes.
  - Compatibility claims come only from `docs/clients.md`.
  - Plan and region limits are stated with the vendor's own words and a date, for example "as of
    December 2026".
- **Buttons:** verb first, "Connect to your AI" or "Copy URL", never "Learn more" on its own.
- **Banned:** powerful, seamless, revolutionary, cutting-edge, unlock, supercharge, AI-powered,
  game-changer, and emoji.

## 10. Accessibility

Reviewers treat any of these as a blocker:
- axe finds no serious or critical violations on `/`, `/help` and `/privacy`, in both themes, at
  1280px and 375px. Extend the existing Playwright axe specs.
- One `h1` per page, with headings in order and no skipped levels.
- A skip-to-content link that's visible on focus.
- Everything reachable and operable by keyboard, with a visible `:focus-visible` ring (the existing
  `--focus-ring`).
- Copy buttons, disclosures and the video play button have accessible names, and they announce
  state changes.
- Every image has meaningful `alt` text, or `alt=""` if it's decorative. Every clip has a caption
  and a text alternative.
- Colour is never the only signal: status pills carry their word too.
- The contrast test (`theme.test.ts`) covers every new colour pair the page draws.
- The layout works at 200% zoom and at 320px wide with no horizontal scroll.

## 11. Performance

- **Prerendered:** `/`, `/help` and `/privacy` are static HTML.
- **Budget:** HTML, CSS and JS for the landing page together are at most **150 KB gzipped**, not
  counting media. Report the real number in the PR.
- **Loading:**
  - The largest contentful paint is the hero text or the graph panel, never a video.
  - Media below the fold loads lazily.
  - Zero cumulative layout shift from media: always set dimensions.
- **Graph:** the hero graph's data is inlined at build time, with no network request.

## 12. Tests and acceptance

The PR is done when all of these hold:
- Rust tests cover the routing:
  - `/`, `/help` and `/privacy` are public when signed out;
  - `/` still serves the dashboard when signed in;
  - local mode is unchanged.
- Playwright covers:
  - the landing page renders in both themes;
  - the copy button works and announces;
  - anchor links work;
  - client cards show the status from `docs/clients.md`;
  - axe passes as described in section 10.
- A test fails if the tool reference and the server's tool list differ.
- A test fails if a client card and `docs/clients.md` differ.
- The media budget check fails the build if `web/static/media/` goes over 25 MB, or any clip over
  3 MB.
- The PR description includes:
  - screenshots of every section in light and dark, at 1280px and 375px;
  - the landing bundle size;
  - the total media size;
  - the headline candidates for the owner to pick.

## 13. Decisions for the owner

The builder doesn't decide these; ask in the PR.
- The final headline and subhead, from the candidates.
- Whether to show vendor logos or text names on the client cards.
- The YouTube demo link, once it exists (T6.3, #24).
- The hackathon entry link, once it exists (T6.4, #25).

The header's theme button cycles between system, light and dark. From system,
the first click chooses the opposite of the current system appearance. Continue
clicking until the button announces “system” to follow system changes again.
