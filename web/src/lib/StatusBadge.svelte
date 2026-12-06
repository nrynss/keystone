<script lang="ts">
  import { statusLabel } from "./format";

  let { status }: { status: string | null | undefined } = $props();
</script>

<span class="badge" data-status={status ?? "unknown"}>{statusLabel(status)}</span>

<style>
  .badge {
    display: inline-block;
    padding: 0 0.55em;
    border: 1px solid var(--line);
    border-radius: 999px;
    background: var(--raised);
    color: var(--dim);
    font-size: 0.8rem;
    white-space: nowrap;
  }
  [data-status="seen"] {
    color: var(--text);
    background: var(--sunken);
  }
  [data-status="practising"] {
    color: var(--accent);
    background: var(--accent-soft);
    border-color: var(--accent);
  }
  [data-status="mastered"] {
    color: var(--ok);
    background: var(--ok-soft);
    border-color: var(--ok);
  }
  [data-status="due"] {
    color: var(--warn);
    background: var(--warn-soft);
    border-color: var(--warn);
  }
  [data-status="slipped"] {
    color: var(--stop);
    background: var(--stop-soft);
    border-color: var(--stop);
  }
</style>
