<!--
  Inline accent color picker for a provider instance: palette presets,
  custom #rrggbb hex input, and Clear action.
-->
<script lang="ts">
  import { plainText } from "../../../text-entry";
  import { Popover } from "bits-ui";
  import Icon from "../../primitives/Icon.svelte";
  import { ACCENT_COLOR_PRESETS } from "./providerDriverMeta";
  import { normalizeAccentColor } from "./providerStatus";

  let {
    displayName,
    value,
    disabled = false,
    onCommit,
  }: {
    displayName: string;
    value: string | null | undefined;
    disabled?: boolean;
    onCommit: (next: string) => void;
  } = $props();

  let open = $state(false);
  let hexDraft = $state("");

  const normalized = $derived(normalizeAccentColor(value));

  $effect(() => {
    hexDraft = normalized ?? "";
  });

  function selectColor(color: string): void {
    const clean = normalizeAccentColor(color) ?? "";
    onCommit(clean);
    open = false;
  }

  function commitHex(): void {
    const clean = normalizeAccentColor(hexDraft);
    if (clean) {
      onCommit(clean);
      open = false;
    }
  }
</script>

<Popover.Root bind:open>
  <Popover.Trigger
    type="button"
    {disabled}
    class="inline-flex size-7 shrink-0 items-center justify-center rounded-md border border-line transition-colors hover:border-border disabled:opacity-50"
    style={normalized ? `background-color: ${normalized}; border-color: ${normalized};` : undefined}
    aria-label={normalized ? `Change accent color for ${displayName}` : `Add accent color for ${displayName}`}
    title={normalized ? `Accent color ${normalized}` : "Set accent color"}
    data-testid="provider-accent-trigger"
  >
    {#if !normalized}
      <Icon name="plus" size={12} class="text-muted" />
    {/if}
  </Popover.Trigger>
  <Popover.Portal>
    <Popover.Content
      side="bottom"
      align="start"
      sideOffset={6}
      class="z-50 w-56 pop-surface p-3"
      data-testid="provider-accent-popover"
    >
      <p class="mb-2 text-2xs font-medium text-muted">Accent color</p>
      <div class="grid grid-cols-8 gap-1.5">
        {#each ACCENT_COLOR_PRESETS as preset (preset)}
          <button data-testid="provider-accent-{preset}"
            type="button"
            class="size-5 rounded-full border transition-transform hover:scale-110 {normalized === preset ? 'ring-2 ring-fg ring-offset-1 ring-offset-pop' : 'border-black/20'}"
            style="background-color: {preset};"
            aria-label="Set accent color {preset}"
            onclick={() => selectColor(preset)}
          ></button>
        {/each}
      </div>
      <form
        class="mt-3 flex items-center gap-1.5"
        onsubmit={(e) => {
          e.preventDefault();
          commitHex();
        }}
      >
        <input {...plainText} data-testid="provider-accent-hex"
          type="text"
          class="field !h-7 flex-1 font-mono text-xs"
          placeholder="#2563eb"
          aria-label="Custom hex accent color"
          bind:value={hexDraft}
        />
        <button data-testid="provider-accent-hex-apply" type="submit" class="btn btn-sm !h-7" disabled={!normalizeAccentColor(hexDraft)}>Set</button>
      </form>
      {#if normalized}
        <div class="mt-2 border-t border-line pt-2">
          <button data-testid="provider-accent-clear"
            type="button"
            class="btn btn-sm btn-ghost w-full justify-start text-xs text-muted"
            onclick={() => selectColor("")}
          >
            <Icon name="x" size={12} />Clear color
          </button>
        </div>
      {/if}
    </Popover.Content>
  </Popover.Portal>
</Popover.Root>
