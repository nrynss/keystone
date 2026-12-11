<script lang="ts">
  import { untrack } from "svelte";
  import { goto } from "$app/navigation";
  import type { ConceptSummary, Edge } from "./types";
  import {
    TOPIC_MAP_LINE_PX,
    TOPIC_MAP_MARKER_REF_X,
    TOPIC_MAP_MARKER_SIZE_PX,
    layoutTopicMap,
    statusLabel,
    type TopicMapLayoutNode,
    type TopicMapNodeStyle
  } from "./format";
  // `interactive` defaults to the dashboard behaviour (nodes link to the student's page).
  // The landing page turns it off: its nodes are a picture of a sample guide, and a link
  // would send a signed-out visitor to sign-in. `nodeStyle` picks the compact pill
  // (name inside the node, the default on both surfaces) or the dot with its label
  // beside it; see layoutTopicMap in format.ts for the geometry of both.
  // `highlightedNodeIds`/`highlightedEdgeKeys` (the /relate page, #75) name one path to
  // draw at full strength while everything else dims, like the hover dimming below;
  // edge keys are "from->to" in the input Edge convention. Both default to empty, which
  // leaves every other surface exactly as it was.
  let {
    concepts,
    edges,
    riskIds,
    student,
    selected,
    interactive = true,
    compact = false,
    nodeStyle = "pill",
    instanceId,
    highlightedNodeIds = [],
    highlightedEdgeKeys = []
  }: {
    concepts: ConceptSummary[];
    edges: Edge[];
    riskIds: string[];
    student: string;
    selected: string | null;
    interactive?: boolean;
    compact?: boolean;
    nodeStyle?: TopicMapNodeStyle;
    instanceId?: string;
    highlightedNodeIds?: string[];
    highlightedEdgeKeys?: string[];
  } = $props();

  const layout = $derived(layoutTopicMap(concepts, edges, { nodeStyle }));

  // One marker id namespace per component instance, suffixed per subject group, so
  // several maps (or several subject groups on one page) never share a marker.
  const uid = untrack(() => instanceId ?? `topic-map-${Math.random().toString(36).slice(2, 10)}`);

  const risk = $derived(new Set(riskIds));
  const nodeLabel = (n: { name: string; status: string; dependents: number; id: string }) =>
    `${n.name}: ${risk.has(n.id) ? "worth rechecking, " : ""}${statusLabel(n.status)}, needed by ${n.dependents} other ${n.dependents === 1 ? "topic" : "topics"}`;

  // Direct neighbours (prerequisites + dependents) for the hover/focus highlight:
  // while a topic is active, everything not incident to it dims. Hover and focus
  // are tracked separately (hover wins while present) so leaving with the mouse
  // does not clear a keyboard focus highlight, and blurring does not clear a
  // hover that is still over a node.
  let hoverId = $state<string | null>(null);
  let focusId = $state<string | null>(null);
  const activeId = $derived(hoverId ?? focusId);
  const neighbours = $derived.by(() => {
    const out = new Map<string, Set<string>>(concepts.map((c) => [c.id, new Set<string>()]));
    for (const e of edges) {
      out.get(e.from)?.add(e.to);
      out.get(e.to)?.add(e.from);
    }
    return out;
  });
  const highlightedNodes = $derived(new Set(highlightedNodeIds));
  const highlightedEdges = $derived(new Set(highlightedEdgeKeys));
  // A laid-out edge runs source (prerequisite) -> target (dependent); its input key is
  // the reverse, "dependent->prerequisite", matching the Edge[] convention above.
  const isHighlightedEdge = (source: string, target: string) => highlightedEdges.has(`${target}->${source}`);
  const isDim = (id: string) =>
    activeId !== null && id !== activeId && !(neighbours.get(activeId)?.has(id) ?? false);
  // The static path highlight pales off-path node shapes only, never their text: a dimmed
  // label fails colour-contrast checks (axe), while a pale shape still reads as “not on
  // the path”. Hover dimming above stays whole-node, as on the dashboard.
  const isPathDim = (id: string) => highlightedNodes.size > 0 && !highlightedNodes.has(id);
  const isEdgeDim = (source: string, target: string) =>
    !isHighlightedEdge(source, target) &&
    ((highlightedEdges.size > 0 && !isHighlightedEdge(source, target)) ||
      (activeId !== null && source !== activeId && target !== activeId));

  // Dependents now only thicken the outline a little (and grow a dot from 6px to
  // 10px; see format.ts) instead of ballooning the node's size. The count itself
  // lives in the hover title / accessible label (nodeLabel), not under the node.
  const dependentStroke = (n: TopicMapLayoutNode, maxDependents: number) =>
    1.25 + 1.25 * Math.sqrt(Math.max(0, n.dependents) / maxDependents);
  const firstBaseline = (n: TopicMapLayoutNode) =>
    n.cy - ((n.lines.length - 1) * TOPIC_MAP_LINE_PX) / 2 + 4.5;
</script>

{#if !concepts.length}
  <p class="muted">No map yet. The map appears once topics and what each one needs first are added.</p>
{:else}
  {#if !compact}
  <p class="explanation">
    Read left to right: learn this, then that. Arrows point from a topic to the topics that need
    it next. Colour shows progress — see the key{#if interactive} — and hovering a topic highlights
    what it needs first and what needs it{/if}. A red ring means worth rechecking: a topic it needs first needs
    practice again.
  </p>
  <div class="legend" aria-label="Map key">
    {#each ["not_started", "seen", "practising", "mastered", "slipped", "due"] as status}
      <span><i class={status}></i>{statusLabel(status)}</span>
    {/each}
    <span><i class="risk"></i>worth rechecking</span>
  </div>

  {/if}

  {#snippet nodeBody(node: TopicMapLayoutNode, strokeWidth: number)}
    <title>{nodeLabel(node)}</title>
    {#if nodeStyle === "pill"}
      {#if risk.has(node.id)}
        <rect
          class="risk-ring"
          x={node.x - 3}
          y={node.y - 3}
          width={node.width + 6}
          height={node.height + 6}
          rx={(node.height + 6) / 2}
        />
      {/if}
      <rect
        class={`node-shape ${node.status}`}
        x={node.x}
        y={node.y}
        width={node.width}
        height={node.height}
        rx={node.height / 2}
        style={`stroke-width:${strokeWidth}px`}
      />
      <text class="node-label" x={node.cx} y={firstBaseline(node)} text-anchor="middle"
        >{#each node.lines as line, i}<tspan x={node.cx} dy={i === 0 ? 0 : TOPIC_MAP_LINE_PX}>{line}</tspan>{/each}</text
      >
    {:else}
      {#if risk.has(node.id)}
        <circle class="risk-ring" cx={node.cx} cy={node.cy} r={node.radius + 3} />
      {/if}
      <circle
        class={`node-shape ${node.status}`}
        cx={node.cx}
        cy={node.cy}
        r={node.radius}
        style={`stroke-width:${strokeWidth}px`}
      />
      <text class="node-label" x={node.cx + node.radius + 10} y={firstBaseline(node)}
        >{#each node.lines as line, i}<tspan x={node.cx + node.radius + 10} dy={i === 0 ? 0 : TOPIC_MAP_LINE_PX}>{line}</tspan>{/each}</text
      >
    {/if}
  {/snippet}

  {#each layout.groups as group, groupIndex (group.subjectId ?? groupIndex)}
    {@const groupName = group.subjectName ?? group.subjectId ?? "Topics"}
    {@const maxDependents = Math.max(1, ...group.nodes.map((n) => n.dependents))}
    {@const markerId = `${uid}-${groupIndex}`}
    {#if layout.groups.length > 1}
      <h3 class="subject-heading">{groupName}</h3>
    {/if}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex: the region can be scrolled with a keyboard -->
    <div
      class="graph-scroll"
      class:compact
      tabindex={compact ? undefined : 0}
      role={compact ? undefined : "region"}
      aria-label={!compact ? (layout.groups.length > 1 ? `Scrollable topic map, ${groupName}` : "Scrollable topic map") : undefined}
    >
      <svg
        viewBox={`0 0 ${group.width} ${group.height}`}
        width={group.width}
        height={group.height}
        aria-label={layout.groups.length > 1
          ? `Topic map for ${groupName}, topics needed first on the left`
          : "Topic map, topics needed first on the left"}
      >
        <defs>
          <marker
            id={markerId}
            viewBox={`0 0 ${TOPIC_MAP_MARKER_SIZE_PX} ${TOPIC_MAP_MARKER_SIZE_PX}`}
            refX={TOPIC_MAP_MARKER_REF_X}
            refY={TOPIC_MAP_MARKER_SIZE_PX / 2}
            markerWidth={TOPIC_MAP_MARKER_SIZE_PX}
            markerHeight={TOPIC_MAP_MARKER_SIZE_PX}
            markerUnits="userSpaceOnUse"
            orient="auto-start-reverse"
          >
            <path
              class="arrow-head"
              d={`M 0 0 L ${TOPIC_MAP_MARKER_SIZE_PX} ${TOPIC_MAP_MARKER_SIZE_PX / 2} L 0 ${TOPIC_MAP_MARKER_SIZE_PX} z`}
            />
          </marker>
        </defs>
        {#each group.edges as edge (edge.source + "->" + edge.target)}
          <path
            class="edge"
            class:dim={isEdgeDim(edge.source, edge.target)}
            class:highlighted={isHighlightedEdge(edge.source, edge.target)}
            d={edge.path}
            marker-end={`url(#${markerId})`}
            data-source={edge.source}
            data-target={edge.target}
            data-highlighted={isHighlightedEdge(edge.source, edge.target) || undefined}
          />
        {/each}
        {#each group.nodes as node (node.id)}
          {#if interactive}
            <a
              class:dim={isDim(node.id)}
              class:path-dim={isPathDim(node.id)}
              href={`/students/${encodeURIComponent(student)}?concept=${encodeURIComponent(node.id)}`}
              aria-label={nodeLabel(node)}
              aria-current={selected === node.id ? "true" : undefined}
              data-testid={`graph-node-${node.id}`}
              data-risk={risk.has(node.id)}
              data-highlighted={highlightedNodes.has(node.id) || undefined}
              onmouseenter={() => (hoverId = node.id)}
              onmouseleave={() => {
                if (hoverId === node.id) hoverId = null;
              }}
              onfocus={() => (focusId = node.id)}
              onblur={(event) => {
                // Focus moving within this node's own subtree is not a blur away.
                const next = event.relatedTarget;
                if (!(next instanceof Node && event.currentTarget.contains(next))) focusId = null;
              }}
              onkeydown={(event) => {
                // Anchors natively activate on Enter but not Space; give Space the
                // same navigation (a programmatic click() on an SVG anchor does
                // not reliably trigger the client router, so navigate directly).
                if (event.key === " ") {
                  event.preventDefault();
                  void goto(`/students/${encodeURIComponent(student)}?concept=${encodeURIComponent(node.id)}`);
                }
              }}
            >
              {@render nodeBody(node, dependentStroke(node, maxDependents))}
            </a>
          {:else}
            <g
              class:dim={isDim(node.id)}
              class:path-dim={isPathDim(node.id)}
              data-testid={`graph-node-${node.id}`}
              data-risk={risk.has(node.id)}
              data-highlighted={highlightedNodes.has(node.id) || undefined}
              aria-label={nodeLabel(node)}
            >
              {@render nodeBody(node, dependentStroke(node, maxDependents))}
            </g>
          {/if}
        {/each}
      </svg>
    </div>
  {/each}
{/if}

<style>
  .explanation, .muted { color: var(--dim); margin: 0 0 .6rem; }
  .legend { display: flex; flex-wrap: wrap; gap: .4rem 1rem; color: var(--dim); font-size: .8rem; }
  .legend span { display: inline-flex; align-items: center; gap: .3rem; }
  .legend i { width: 1.5rem; height: .85rem; border: 2px solid var(--dim); border-radius: 999px; }
  .subject-heading { font-size: .9rem; color: var(--dim); margin: .9rem 0 .2rem; }
  /* The 36rem cap stays only as a safety valve for very large records: a widest
     layer of about a dozen two-line pills fits inside it without scrolling. */
  .graph-scroll { overflow: auto; max-height: 36rem; margin-top: .5rem; }
  svg { display: block; max-width: none; }
  .compact svg { max-width: 100%; height: auto; }
  /* --accent reaches 6.5:1 or better against ground and surface in both themes
     (see the contrast gate in theme.test.ts), comfortably past the 3:1 non-text
     target for edges and arrowheads; the old --line edge colour did not. */
  .edge { fill: none; stroke: var(--accent); stroke-width: 1.5; }
  .edge.highlighted { stroke-width: 3; }
  [data-highlighted="true"] .node-shape { stroke: var(--accent); }
  .arrow-head { fill: var(--accent); }
  .node-shape { stroke: var(--dim); stroke-width: 1.5; }
  /* Status: fill and border together, a progression from empty to solid green (app.css
     --st-* tokens). Colour is the only status cue on a node, so each step differs in both. */
  .not_started { fill: var(--st-new-fill); stroke: var(--st-new-line); background: var(--st-new-fill); border-color: var(--st-new-line); }
  .seen { fill: var(--st-seen-fill); stroke: var(--st-seen-line); background: var(--st-seen-fill); border-color: var(--st-seen-line); }
  .practising { fill: var(--st-prac-fill); stroke: var(--st-prac-line); background: var(--st-prac-fill); border-color: var(--st-prac-line); }
  .mastered { fill: var(--st-mast-fill); stroke: var(--st-mast-line); background: var(--st-mast-fill); border-color: var(--st-mast-line); }
  .slipped { fill: var(--st-slip-fill); stroke: var(--st-slip-line); background: var(--st-slip-fill); border-color: var(--st-slip-line); }
  .due { fill: var(--st-due-fill); stroke: var(--st-due-line); background: var(--st-due-fill); border-color: var(--st-due-line); stroke-dasharray: 4 2; border-style: dashed; }
  .risk-ring { fill: none; stroke: var(--stop); stroke-width: 2.5; }
  .legend i.risk { stroke: var(--stop); border-color: var(--stop); background: var(--stop-soft); }
  text { fill: var(--text); font-size: 12.5px; }
  .dim { opacity: .18; }
  .path-dim .node-shape { fill: var(--surface); stroke: var(--faint); }
  a:hover .node-shape, a[aria-current="true"] .node-shape { stroke: var(--accent); stroke-width: 3.5; }
  a:focus-visible { outline: none; }
  a:focus-visible .node-shape { stroke: var(--accent); stroke-width: 3.5; stroke-dasharray: 3 2; filter: drop-shadow(0 0 3px var(--accent)); }
</style>
