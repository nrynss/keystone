# Media

Demo media for the landing page's "The same lesson in every client" section: one "Binary"
lesson shown in Claude, ChatGPT and Grok, then the dashboard. Remaining MediaSlot
placeholders (connect guides, dashboard tour) still name the file that will replace them,
for example `connect-claude-web-01` or `session-gate-why-01`.

Files follow docs/design/landing-page.md section 8:

- clips: H.264 MP4, at most 20 seconds and at most 3 MB each, no audio, kebab-case names
  (`demo-*-binary.mp4`, 1280 wide; the shoot's height is about 654 to 778, not 800);
- screenshots: AVIF with WebP fallback, at most 1600px wide (`demo-*.avif` and `.webp`),
  used as clip posters and as the `<picture>` stills;
- total media in this directory at most 25 MB: `npm run build` runs
  `scripts/check-media.mjs`, which fails past those budgets;
- the full demo video is hosted externally, never shipped in the binary.

Dark only: the shoot captured the dark theme alone, so each screenshot ships as a single
dark variant that both light and dark themes use. No light versions are faked; replace the
files with light and dark pairs if light captures are made. The PNG originals and raw takes
stay outside the repo.

The demo video slot on the landing page is a poster placeholder until its link exists; do not
invent a URL for it.
