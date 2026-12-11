<script lang="ts">
  let {
    text,
    label,
    field = false
  }: { text: string; label: string; field?: boolean } = $props();

  let copyState = $state<"idle" | "copied" | "failed">("idle");
  let timer: ReturnType<typeof setTimeout> | undefined;

  // svelte-ignore non_reactive_update: bind:this target, only read inside the copy handler
  let inputEl: HTMLInputElement | null = null;

  async function copy() {
    let ok = false;
    try {
      await navigator.clipboard.writeText(text);
      ok = true;
    } catch {
      // No clipboard API (insecure context, denied permission): fall back to selecting
      // the field's own input (or a temporary textarea) and the legacy copy command.
      try {
        if (inputEl) {
          inputEl.focus();
          inputEl.select();
          ok = document.execCommand("copy");
        } else {
          const area = document.createElement("textarea");
          area.value = text;
          area.setAttribute("readonly", "");
          area.style.position = "fixed";
          area.style.opacity = "0";
          document.body.appendChild(area);
          area.select();
          ok = document.execCommand("copy");
          area.remove();
        }
      } catch {
        ok = false;
      }
    }
    copyState = ok ? "copied" : "failed";
    clearTimeout(timer);
    timer = setTimeout(() => (copyState = "idle"), 3000);
  }
</script>

{#if field}
  <span class="copy-field">
    <input bind:this={inputEl} class="num" type="text" readonly value={text} aria-label={label} />
    <button type="button" onclick={copy}>{copyState === "copied" ? "Copied" : "Copy URL"}</button>
  </span>
{:else}
  <button type="button" class="copy-btn" aria-label={label} onclick={copy}>
    {copyState === "copied" ? "Copied" : "Copy"}
  </button>
{/if}
<span class="visually-hidden" role="status" aria-live="polite">
  {copyState === "copied" ? `Copied: ${text}` : copyState === "failed" ? "Copy failed. Select the text and copy it manually." : ""}
</span>

<style>
  .copy-field {
    display: flex;
    gap: 0.5rem;
    flex-wrap: wrap;
  }
  .copy-field input {
    flex: 1 1 16rem;
    min-width: 0;
    padding: 0.55rem 0.75rem;
    border: 1px solid var(--line);
    border-radius: var(--radius-control);
    background: var(--sunken);
    color: var(--text);
    font-size: 0.9rem;
  }
  button {
    padding: 0.55rem 1rem;
    border: 1px solid var(--accent);
    border-radius: var(--radius-control);
    background: var(--accent);
    color: var(--on-accent);
    font: inherit;
    font-weight: 600;
    cursor: pointer;
  }
  button:hover {
    filter: brightness(1.08);
  }
  .copy-btn {
    padding: 0.35rem 0.8rem;
    font-size: 0.85rem;
    font-weight: 550;
    background: var(--surface);
    color: var(--accent);
    border-color: var(--line);
  }
  .visually-hidden {
    position: absolute;
    width: 1px;
    height: 1px;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }
</style>
