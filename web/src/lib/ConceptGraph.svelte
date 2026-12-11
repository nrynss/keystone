<script lang="ts">
  import type { ConceptSummary, Edge } from "./types";
  import { statusLabel, wrapLabel } from "./format";
  // `interactive` defaults to the dashboard behaviour (nodes link to the student's page).
  // The landing page turns it off: its nodes are a picture of a sample guide, and a link
  // would send a signed-out visitor to sign-in.
  let { concepts, edges, riskIds, student, selected, interactive = true }: { concepts: ConceptSummary[]; edges: Edge[]; riskIds: string[]; student: string; selected: string | null; interactive?: boolean } = $props();
  const ROW_H = 170;
  const layout = $derived.by(() => {
    const depths = new Map(concepts.map(c => [c.id, 0]));
    const remaining = new Map(concepts.map(c => [c.id, 0]));
    const dependents = new Map(concepts.map(c => [c.id, [] as string[]]));
    for (const e of edges) {
      if (!remaining.has(e.from) || !remaining.has(e.to)) continue;
      remaining.set(e.from, remaining.get(e.from)! + 1);
      dependents.get(e.to)!.push(e.from);
    }
    const queue = concepts.filter(c => remaining.get(c.id) === 0).map(c => c.id);
    for (let i = 0; i < queue.length; i++) {
      const id = queue[i];
      for (const dependent of dependents.get(id) ?? []) {
        depths.set(dependent, Math.max(depths.get(dependent)!, depths.get(id)! + 1));
        remaining.set(dependent, remaining.get(dependent)! - 1);
        if (remaining.get(dependent) === 0) queue.push(dependent);
      }
    }
    const rows = new Map<number, number>();
    const maxDependents = Math.max(1, ...concepts.map(c => c.dependents));
    const nodes = concepts.map(c => {
      const depth = depths.get(c.id) ?? 0, row = rows.get(depth) ?? 0;
      rows.set(depth, row + 1);
      const radius = 22 + 16 * Math.sqrt(c.dependents / maxDependents);
      const lines = wrapLabel(c.name);
      return { ...c, x: 110 + depth * 220, y: 50 + row * ROW_H, radius, lines, linesY: 50 + row * ROW_H + radius + 20 };
    });
    const byId = new Map(nodes.map(n => [n.id, n]));
    return { nodes, lines: edges.flatMap(e => {
      const from = byId.get(e.from), to = byId.get(e.to);
      return from && to ? [{ from, to }] : [];
    }), width: Math.max(360, 220 * (Math.max(0, ...depths.values()) + 1)), height: ROW_H * Math.max(1, ...rows.values()) + 30 };
  });
  const risk = $derived(new Set(riskIds));
  const nodeLabel = (n: { name: string; status: string; dependents: number; id: string }) =>
    `${n.name}: ${risk.has(n.id) ? "worth rechecking, " : ""}${statusLabel(n.status)}, needed by ${n.dependents} other ${n.dependents === 1 ? "topic" : "topics"}`;
</script>
{#if !concepts.length}
  <p class="muted">No map yet. The map appears once topics and what each one needs first are added.</p>
{:else}
  <p class="explanation">Topics on the left are needed first. Bigger circles are needed by more topics. A red outline means worth rechecking: a topic it needs first needs practice again.</p>
  <div class="legend" aria-label="Map key">
    {#each ["not_started", "seen", "practising", "mastered", "slipped", "due"] as status}
      <span><i class={status}></i>{statusLabel(status)}</span>
    {/each}
    <span><i class="risk"></i>worth rechecking</span>
  </div>
  <!-- svelte-ignore a11y_no_noninteractive_tabindex: the region can be scrolled with a keyboard -->
  <div class="graph-scroll" tabindex="0" role="region" aria-label="Scrollable topic map">
    <svg viewBox={`0 0 ${layout.width} ${layout.height}`} width={layout.width} height={layout.height} aria-label="Topic map, topics needed first on the left">
      {#each layout.lines as line}<line x1={line.to.x} y1={line.to.y} x2={line.from.x} y2={line.from.y} />{/each}
      {#each layout.nodes as node (node.id)}
        {#snippet nodeBody()}
          <title>{nodeLabel(node)}</title>
          <circle class={`${node.status} ${risk.has(node.id) ? "risk" : ""}`} cx={node.x} cy={node.y} r={node.radius} />
          <text x={node.x} y={node.linesY} text-anchor="middle">{#each node.lines as line, i}<tspan x={node.x} dy={i === 0 ? 0 : 16}>{line}</tspan>{/each}</text>{" "}
          <text class:risk-label={risk.has(node.id)} class="status-label" x={node.x} y={node.linesY + node.lines.length * 16 + 4} text-anchor="middle">{risk.has(node.id) ? "worth rechecking" : statusLabel(node.status)}</text>
        {/snippet}
        {#if interactive}
          <a href={`/students/${encodeURIComponent(student)}?concept=${encodeURIComponent(node.id)}`} aria-label={nodeLabel(node)} aria-current={selected === node.id ? "true" : undefined} data-testid={`graph-node-${node.id}`} data-risk={risk.has(node.id)}>
            {@render nodeBody()}
          </a>
        {:else}
          <g data-testid={`graph-node-${node.id}`} data-risk={risk.has(node.id)} aria-label={nodeLabel(node)}>
            {@render nodeBody()}
          </g>
        {/if}
      {/each}
    </svg>
  </div>
{/if}
<style>
  .explanation, .muted { color: var(--dim); margin: 0 0 .6rem; }
  .legend { display: flex; flex-wrap: wrap; gap: .4rem 1rem; color: var(--dim); font-size: .8rem; }
  .legend span { display: inline-flex; align-items: center; gap: .3rem; }
  .legend i { width: .8rem; height: .8rem; border: 2px solid var(--dim); border-radius: 50%; }
  .graph-scroll { overflow: auto; max-height: 36rem; margin-top: .5rem; }
  svg { display: block; max-width: none; }
  line { stroke: var(--faint); stroke-width: 2; }
  circle { stroke: var(--dim); stroke-width: 2; }
  .not_started { fill: var(--sunken); background: var(--sunken); }
  .seen { fill: var(--accent-soft); background: var(--accent-soft); }
  .practising { fill: var(--warn-soft); background: var(--warn-soft); }
  .mastered { fill: var(--ok-soft); background: var(--ok-soft); }
  .slipped { fill: var(--stop-soft); background: var(--stop-soft); }
  .due { fill: var(--raised); background: var(--raised); stroke-dasharray: 4 2; }
  circle.risk, .legend i.risk { stroke: var(--stop); border-color: var(--stop); stroke-width: 5; background: var(--stop-soft); }
  text { fill: var(--text); font-size: 13px; }
  a:hover circle, a:focus circle, a[aria-current="true"] circle { stroke-width: 5; }
  a:focus-visible { outline: none; }
  a:focus-visible circle { stroke-dasharray: 3 2; filter: drop-shadow(0 0 3px var(--accent)); }
  .status-label { fill: var(--dim); font-size: 12px; }
  .risk-label { fill: var(--stop); font-weight: 700; font-size: 12px; }
</style>
