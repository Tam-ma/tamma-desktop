<!--
  Step progress header for the 3-step Add Provider wizard
  (Provider → Setup & Identity → Sign in), modeled on T3 Code's
  AddProviderInstanceWizardSteps.
-->
<script lang="ts">
  import { i18n } from "../../../i18n/i18n.svelte";
  import Icon from "../../primitives/Icon.svelte";
  import { ADD_PROVIDER_WIZARD_STEPS } from "./AddProviderInstanceDialog.logic";

  let {
    currentStep,
    summaries,
    createdInstanceId,
    onStepClick,
  }: {
    currentStep: number;
    summaries: readonly (string | null)[];
    createdInstanceId: string | null;
    onStepClick: (step: number) => void;
  } = $props();
</script>

<nav aria-label={i18n.t("providers.add.steps")} class="grid grid-cols-3 gap-2">
  {#each ADD_PROVIDER_WIZARD_STEPS as title, index (title)}
    {@const isCurrent = index === currentStep}
    {@const isCompleted = index < currentStep}
    {@const locked = createdInstanceId !== null && index < ADD_PROVIDER_WIZARD_STEPS.length - 1}
    {@const summary = summaries[index] ?? null}
    <button
      type="button"
      disabled={locked}
      aria-current={isCurrent ? "step" : undefined}
      data-testid="wizard-step-{index}"
      class="flex items-center gap-2 rounded-lg border px-2.5 py-2 text-start transition-colors disabled:opacity-60 {isCurrent
        ? 'border-accent/60 bg-surface-2 text-fg'
        : isCompleted
          ? 'border-line bg-surface text-fg hover:border-border'
          : 'border-line bg-bg/40 text-muted hover:border-line'}"
      onclick={() => onStepClick(index)}
    >
      <span
        class="flex size-5 shrink-0 items-center justify-center rounded-full text-2xs font-semibold {isCurrent
          ? 'bg-accent text-white'
          : isCompleted
            ? 'bg-ok/20 text-ok'
            : 'bg-surface-2 text-muted'}"
      >
        {#if isCompleted}
          <Icon name="check" size={11} />
        {:else}
          {i18n.number(index + 1)}
        {/if}
      </span>
      <span class="min-w-0 flex-1">
        <span class="block truncate text-xs font-medium">{i18n.t(title)}</span>
        {#if summary}
          <span class="block truncate text-2xs text-faint">{summary}</span>
        {/if}
      </span>
    </button>
  {/each}
</nav>
