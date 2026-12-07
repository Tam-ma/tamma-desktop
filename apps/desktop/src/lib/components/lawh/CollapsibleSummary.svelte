<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";

  let { text, class: className }: { text: string; class: string } = $props();
  const id = $props.id();
  let paragraph: HTMLParagraphElement;
  let expanded = $state(false);
  let clipped = $state(false);

  $effect(() => {
    // Measure the clamped text again when the content or available width changes.
    void text;
    if (expanded) return;
    const measure = () => { clipped = paragraph.scrollHeight > paragraph.clientHeight; };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(paragraph);
    return () => observer.disconnect();
  });
</script>

<p {id} bind:this={paragraph} class={className} class:line-clamp-3={!expanded}>{text}</p>
{#if clipped || expanded}
  <button data-testid="summary-toggle-{id}" type="button" class="mt-1 text-xs text-accent" aria-expanded={expanded} aria-controls={id} onclick={() => (expanded = !expanded)}>
    {i18n.t(expanded ? "approval.showLess" : "decision.showMore")}
  </button>
{/if}
