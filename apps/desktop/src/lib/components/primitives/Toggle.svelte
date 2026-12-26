<!-- Accessible switch (role="switch") with a visible label and a stable test id (#240). -->
<script lang="ts">
  let {
    checked,
    label,
    hint = undefined,
    onchange,
    disabled = false,
    testId,
  }: { checked: boolean; label: string; hint?: string | undefined; onchange: (v: boolean) => void; disabled?: boolean; testId: string } = $props();
  const uid = $props.id();
  const hintId = $derived(hint ? `${uid}-hint` : undefined);
</script>

<label class="flex cursor-pointer items-start justify-between gap-4 py-1.5 {disabled ? 'opacity-50' : ''}">
  <span class="min-w-0">
    <span class="block text-[13px]">{label}</span>
    {#if hint}<span id={hintId} class="block text-xs text-muted">{hint}</span>{/if}
  </span>
  <button
    type="button"
    role="switch"
    aria-checked={checked}
    aria-label={label}
    aria-describedby={hintId}
    data-testid={testId}
    {disabled}
    class="relative mt-0.5 inline-flex h-5 w-9 shrink-0 items-center rounded-full transition-colors {checked ? 'bg-accent' : 'bg-surface-2 ring-1 ring-border'}"
    onclick={() => onchange(!checked)}
  >
    <span class="block size-4 rounded-full {checked ? 'bg-on-accent' : 'bg-fg'} shadow transition-transform {checked ? 'translate-x-[18px] rtl:-translate-x-[18px]' : 'translate-x-0.5 rtl:-translate-x-0.5'}"></span>
  </button>
</label>
