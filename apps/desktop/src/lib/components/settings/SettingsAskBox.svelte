<!--
  The "Describe a change…" box at the top of Settings: the person writes the
  change in plain words and Tamma proposes it in chat (the former Ask Tamma page).
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { startFailureMessage } from "../../ipc/transport";
  import { i18n } from "../../i18n/i18n.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import Icon from "../primitives/Icon.svelte";

  let question = $state("");
  let answer = $state("");
  let chatError = $state("");
  let asking = $state(false);

  async function ask(): Promise<void> {
    const request = question.trim();
    if (!request || asking) return;
    asking = true;
    answer = "";
    chatError = "";
    try {
      answer = (await daemon.sendOrc(i18n.t("routing.askPrompt", { request }))) ?? i18n.t("routing.sent");
      question = "";
    } catch (cause) {
      chatError = startFailureMessage(cause, i18n.t("chat.uncertain"));
    } finally {
      asking = false;
    }
  }
</script>

<form
  class="flex flex-col gap-1.5"
  data-testid="settings-ask"
  onsubmit={(event) => {
    event.preventDefault();
    void ask();
  }}
>
  <div class="flex items-center gap-2">
    <div class="relative min-w-0 flex-1">
      <Icon name="sparkles" size={13} class="pointer-events-none absolute top-1/2 start-2.5 -translate-y-1/2 text-faint" />
      <input {...plainText}
        class="field !h-8 !ps-8 text-xs"
        placeholder={i18n.t("settings.describeChange")}
        aria-label={i18n.t("settings.describeChange")}
        bind:value={question}
        data-testid="settings-ask-input"
      />
    </div>
    <button type="submit" class="btn btn-sm" disabled={asking || !question.trim() || !daemon.chatProjectId} data-testid="settings-ask-submit">
      {i18n.t(asking ? "routing.asking" : "settings.describeChange.send")}
    </button>
  </div>
  {#if answer}<p class="whitespace-pre-wrap rounded-md bg-surface-2 px-3 py-2 text-xs" role="status" data-testid="settings-ask-answer">{answer}</p>{/if}
  {#if chatError}<p class="text-xs text-danger" role="alert">{chatError}</p>{/if}
</form>
