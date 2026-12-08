<script lang="ts">
  import type { ConceptSummary, Edge } from "./types";
  import { statusLabel } from "./format";
  let { concepts, edges, riskIds, student, selected }: { concepts: ConceptSummary[]; edges: Edge[]; riskIds: string[]; student: string; selected: string | null } = $props();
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
      return { ...c, x: 110 + depth * 220, y: 70 + row * 130, radius: 22 + 16 * Math.sqrt(c.dependents / maxDependents) };
    });
    const byId = new Map(nodes.map(n => [n.id, n]));
    return { nodes, lines: edges.flatMap(e => {
      const from = byId.get(e.from), to = byId.get(e.to);
      return from && to ? [{ from, to }] : [];
    }), width: Math.max(360, 220 * (Math.max(0, ...depths.values()) + 1)), height: 130 * Math.max(1, ...rows.values()) + 25 };
  });
  const risk = $derived(new Set(riskIds));
</script>
{#if !concepts.length}
  <p class="muted">No concepts yet.</p>
{:else}
  <p class="explanation">Prerequisites are on the left. Larger circles support more concepts; red outlines mark at-risk mastered concepts.</p>
  <div class="legend" aria-label="Graph status legend">
    {#each ["not_started", "seen", "practising", "mastered", "slipped", "due"] as status}
      <span><i class={status}></i>{statusLabel(status)}</span>
    {/each}
    <span><i class="risk"></i>at risk</span>
  </div>
  <!-- svelte-ignore a11y_no_noninteractive_tabindex: the region can be scrolled with a keyboard -->
  <div class="graph-scroll" tabindex="0" role="region" aria-label="Scrollable concept graph">
    <svg viewBox={`0 0 ${layout.width} ${layout.height}`} width={layout.width} height={layout.height} aria-label="Concept graph, prerequisites to the left">
      {#each layout.lines as line}<line x1={line.to.x} y1={line.to.y} x2={line.from.x} y2={line.from.y} />{/each}
      {#each layout.nodes as node (node.id)}
        <a href={`/students/${encodeURIComponent(student)}?concept=${encodeURIComponent(node.id)}`} aria-label={`${node.name.length > 23 ? node.name.slice(0, 22) + "…" : node.name} ${risk.has(node.id) ? "At risk" : statusLabel(node.status)}${node.name.length > 23 ? `, ${node.name}` : ""}${risk.has(node.id) ? `, ${statusLabel(node.status)}` : ""}, ${node.dependents} dependents`} aria-current={selected === node.id ? "true" : undefined} data-testid={`graph-node-${node.id}`} data-risk={risk.has(node.id)}>
          <circle class={`${node.status} ${risk.has(node.id) ? "risk" : ""}`} cx={node.x} cy={node.y} r={node.radius} />
          <text x={node.x} y={node.y + 54} text-anchor="middle">{node.name.length > 23 ? node.name.slice(0, 22) + "…" : node.name}</text>{" "}
          <text class:risk-label={risk.has(node.id)} class="status-label" x={node.x} y={node.y + 70} text-anchor="middle">{risk.has(node.id) ? "At risk" : statusLabel(node.status)}</text>
        </a>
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
