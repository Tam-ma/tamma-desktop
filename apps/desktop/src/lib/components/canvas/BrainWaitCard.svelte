<!--
  A question or approval a paused Tamma AI run waits on (`await_human`), styled like the
  provider-turn ApprovalCard. The person picks one of the offered options and may add a note;
  tammad sends both to Tamma AI's respond and nowhere else, and the run carries on. A wait that
  is not answered in time closes on its own (the run stops), which the card states plainly.
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import type { BrainWait } from "../../brain/tamma-ai";
  import { MAX_ANSWER_CHARS } from "../../brain/tamma-ai";
  import { i18n } from "../../i18n/i18n.svelte";
  import { formatCountdown } from "../../usage/limits";
  import Icon from "../primitives/Icon.svelte";

  let {
    wait,
    now,
    onRespond,
    onStop,
  }: {
    wait: BrainWait;
    now: number;
    onRespond: (choice: string, answer: string) => Promise<boolean>;
    onStop?: () => Promise<boolean>;
  } = $props();

  const uid = $props.id();
  const headingId = `${uid}-heading`;
  const noteId = `${uid}-note`;
  let sending = $state<string | null>(null);
  let error = $state<string | null>(null);
  let note = $state("");

  const remaining = $derived(
    wait.expiresAtMs === null || wait.expiresAtMs <= 0 ? null : wait.expiresAtMs - now,
  );
  const expired = $derived(remaining !== null && remaining <= 0);
  const title = $derived(
    wait.kind === "action_approval" && wait.actionKey
      ? i18n.t("tammaAi.wait.approvalTitle", { action: wait.actionKey })
      : i18n.t("tammaAi.wait.title"),
  );

  /**
   * The choice that ends the run (`abort`) gets the app's own words, in the person's language,
   * so it never reads like a Cancel button; every other option shows the label Tamma AI sent.
   */
  function optionLabel(option: BrainWait["options"][number]): string {
    if (option.id === "abort") return i18n.t("devruns.choice.abort");
    return option.label || option.id;
  }

  async function respond(choice: string): Promise<void> {
    sending = choice;
    error = null;
    try {
      const ok = await onRespond(choice, note.slice(0, MAX_ANSWER_CHARS));
      if (ok) note = "";
      else error = i18n.t("approval.failed");
    } finally {
      sending = null;
    }
  }
  async function stopRun(): Promise<void> {
    if (!onStop || sending !== null) return;
    sending = "__stop__";
    error = null;
    try {
      const ok = await onStop();
      if (!ok) error = i18n.t("run.flowOff.cancelFailed");
    } finally {
      sending = null;
    }
  }
</script>

<div class="my-1.5 rounded-lg border border-warn/50 bg-surface-2 px-3 py-2 text-xs" role="group" aria-labelledby={headingId} data-testid="brain-wait-card" data-run={wait.runId} data-wait={wait.waitId}>
  <p id={headingId} class="flex min-w-0 items-center gap-1.5 font-medium">
    <Icon name="shield" size={13} class="shrink-0 text-warn" />
    {title}
  </p>
  {#if wait.question}
    <p class="mt-1.5 whitespace-pre-wrap break-words text-fg select-text" data-testid="brain-wait-question">{wait.question}</p>
  {/if}
  {#if wait.planBody}
    <pre class="mt-1.5 max-h-72 overflow-auto whitespace-pre-wrap break-words rounded-control bg-surface px-2 py-1.5 font-sans text-xs text-fg select-text" data-testid="brain-wait-plan">{wait.planBody}</pre>
  {/if}
  {#if wait.planTruncated}
    <p class="mt-1 text-2xs text-warn" data-testid="brain-wait-plan-truncated">{i18n.t("tammaAi.wait.planTruncated")}</p>
  {/if}
  <label class="mt-2 block text-2xs text-muted" for={noteId}>{i18n.t("tammaAi.wait.answerLabel")}</label>
  <textarea {...plainText}
    id={noteId}
    class="field mt-1 min-h-12 w-full text-xs"
    maxlength={MAX_ANSWER_CHARS}
    bind:value={note}
    disabled={sending !== null || expired}
    data-testid="brain-wait-answer"
  ></textarea>
  <p class="mt-0.5 text-2xs text-faint">{i18n.t("tammaAi.wait.answerHint")}</p>
  <div class="mt-2 flex flex-wrap items-center gap-2">
    {#each wait.options as option, i (option.id)}
      <button
        type="button"
        class="btn btn-sm {i === 0 ? 'btn-primary' : ''}"
        disabled={sending !== null || expired}
        onclick={() => void respond(option.id)}
        data-testid="brain-wait-option"
        data-choice={option.id}
      >
        {sending === option.id ? i18n.t("approval.sending") : optionLabel(option)}
      </button>
    {/each}
    {#if onStop}
      <button
        type="button"
        class="btn btn-sm"
        disabled={sending !== null || expired}
        onclick={() => void stopRun()}
        data-testid="brain-wait-stop"
      >
        {i18n.t("run.flowOff.cancel")}
      </button>
    {/if}
    <span class="ml-auto text-2xs text-faint" data-testid="brain-wait-expiry">
      {remaining === null ? i18n.t("tammaAi.wait.noDeadline") : i18n.t("tammaAi.wait.expires", { time: formatCountdown(Math.max(0, remaining)) })}
    </span>
  </div>
  {#if error}<p class="mt-1 text-danger" role="alert">{error}</p>{/if}
</div>
