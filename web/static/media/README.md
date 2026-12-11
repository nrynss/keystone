# Media

No clips or screenshots ship yet. Every media position on the landing page, the connect
guides and the dashboard tour is a labelled placeholder box (the `MediaSlot` component)
naming the file that will replace it, for example `connect-claude-web-01` or
`session-gate-why-01`.

When the demo shoot's final cuts are ready (raw takes live outside the repo), copy them here
following docs/design/landing-page.md section 8:

- clips: H.264 MP4, 1280×800, at most 20 seconds and at most 3 MB each, no audio;
- screenshots: AVIF with WebP fallback, at most 1600px wide, light and dark variants;
- total media in this directory at most 25 MB — `npm run build` runs
  `scripts/check-media.mjs`, which fails past those budgets;
- the full demo video is hosted externally, never shipped in the binary.

The demo video slot on the landing page is a poster placeholder until its link exists; do not
invent a URL for it.
