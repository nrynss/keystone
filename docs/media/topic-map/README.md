# Topic map screenshots (#72)

The compact, directed topic map in light and dark at 1280px (laptop) and 375px
(phone), on the dashboard and the landing page, plus the alternative node style:

- `dashboard-<light|dark>-<1280|375>.png` — the dashboard map over a
  route-intercepted 27-topic, two-subject record (Alpha and Beta groups; the
  spec's `bigGraphFixture`), showing the grouped All-subjects layout, pill
  nodes, and arrowheads on every prerequisite edge.
- `dashboard-dot-light-1280.png` — the same dashboard map in the alternative
  `dot` node style (small status dot, label beside it), reached with
  `?nodeStyle=dot`.
- `landing-<light|dark>-<1280|375>.png` — the landing hero map over its real
  sample-guide topics (Fractions, Ratios, Decimals, Percentages; all mastered).

Chosen style: **pill** (name inside the node) is the default on both surfaces.
It keeps the full name in the node, caps each column at the widest pill
(168px) however long a name is, and gives a 24px-tall click/focus target; the
dot style needs its column sized for the label beside the dot and its edges
must leave after that label. On the synthetic 27-topic graph used in the unit
tests the two are close (pill 796×320px, dot 768×304px), so the pill's
containment and target size decide it. Dependents now only thicken the
outline (dots grow 6–10px); node size no longer balloon with them.

Captured from the real demo binaries by the gated tests
(`TOPIC_MAP_SCREENSHOTS=1`, skipped in the normal run — one pattern per spec,
since each suite starts its own demo server):

```sh
cargo build --example dashboard_demo --example public_demo
TOPIC_MAP_SCREENSHOTS=1 npx playwright test e2e/dashboard.spec.ts -g "capture topic map dashboard"
TOPIC_MAP_SCREENSHOTS=1 npx playwright test e2e/landing.spec.ts -g "capture topic map landing"
```

(run from `web/`, after `npm run build`). At 375px the dashboard captures show
the map's sideways scroll affordance: the layout keeps its readable size and
scrolls horizontally rather than squeezing.

Owner acceptance on the owner's own record is still outstanding (#72); these
captures are from fixtures and the sample guide, not that record.
