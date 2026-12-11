<script lang="ts">
  /**
   * A labelled placeholder where a clip or screenshot will go (see
   * docs/design/landing-page.md section 8 for naming and formats, and
   * web/static/media/README.md). No media files ship yet: the demo shoot's final cuts
   * replace these boxes, keeping aspect-ratio 16/10 so the layout does not shift.
   */
  let {
    name,
    caption,
    compact = false
  }: { name: string; caption?: string; compact?: boolean } = $props();
</script>

<figure class="slot" class:compact>
  <div class="box" aria-hidden="true">
    <span class="num name">{name}</span>
    <span class="soon">Clip or screenshot coming with the demo shoot</span>
  </div>
  {#if caption}
    <figcaption>{caption}</figcaption>
  {/if}
</figure>

<style>
  .slot {
    margin: 0;
  }
  .box {
    aspect-ratio: 16 / 10;
    border: 1px dashed var(--line);
    border-radius: var(--radius-panel);
    background: var(--sunken);
    color: var(--dim);
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 0.35rem;
    text-align: center;
    padding: 1rem;
  }
  .compact .box {
    aspect-ratio: 16 / 7;
    padding: 0.6rem;
  }
  .name {
    color: var(--text);
    font-size: 0.85rem;
    overflow-wrap: anywhere;
  }
  .soon {
    font-size: 0.8rem;
  }
  figcaption {
    color: var(--dim);
    font-size: 0.85rem;
    margin-top: 0.4rem;
  }
</style>
