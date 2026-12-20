<!--
  The project's chat queue above the message box (#976 A): what the person sent that Tamma has
  not read yet. A waiting message can be edited or removed until Tamma picks it up; one Tamma
  could not read (it failed, or a restart cut its reply off) says why and can be sent again.
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { i18n } from "../../i18n/i18n.svelte";
  import Icon from "../primitives/Icon.svelte";
  import { daemon, type QueuedMessage } from "../../stores/daemon.svelte";

  let { projectId }: { projectId: string } = $props();

  const items = $derived(daemon.chatQueues[projectId] ?? []);
  let editing = $state<string | null>(null);
  let editText = $state("");
  let busy = $state<string | null>(null);
  let error = $state<string | null>(null);

  const STATE_KEY = {
    waiting: "chat.queue.waiting",
    picked: "chat.queue.picked",
    failed: "chat.queue.failed",
    interrupted: "chat.queue.interrupted",
  } as const;

  async function act(item: QueuedMessage, run: () => Promise<void>): Promise<void> {
    busy = item.queueId;
    error = null;
    try {
      await run();
      if (editing === item.queueId) editing = null;
    } catch {
      error = i18n.t("chat.queue.changeFailed");
      await daemon.loadQueue(projectId).catch(() => {});
    } finally {
      busy = null;
    }
  }

  function startEdit(item: QueuedMessage): void {
    editing = item.queueId;
    editText = item.text;
    error = null;
  }

  const changeable = (item: QueuedMessage) => item.state !== "picked";
</script>

{#if items.length > 0}
  <section class="card p-2 text-sm" aria-label={i18n.t("chat.queue.label")} data-testid="chat-queue">
    <h2 class="px-1 pb-1 text-2xs font-semibold text-muted">{i18n.t("chat.queue.label")}</h2>
    <!-- A long queue scrolls inside its card, so it never takes the thread's place. -->
    <ol class="flex max-h-72 flex-col gap-1 overflow-y-auto" data-testid="chat-queue-list">
      {#each items as item (item.queueId)}
        <li class="shrink-0 rounded-control border border-line bg-surface-2 px-2 py-1.5" data-testid="chat-queue-item" data-state={item.state}>
          <div class="flex items-start gap-2">
            <span
              class="mt-0.5 shrink-0 rounded-full px-1.5 text-2xs {item.state === 'failed' || item.state === 'interrupted' ? 'bg-danger/10 text-danger' : 'bg-accent/10 text-accent'}"
              data-testid="chat-queue-state"
            >{i18n.t(STATE_KEY[item.state])}</span>
            {#if editing === item.queueId}
              <textarea {...plainText}
                class="min-h-8 w-full resize-y rounded-control border border-line bg-surface px-2 py-1 text-sm"
                aria-label={i18n.t("chat.queue.edit")}
                bind:value={editText}
                data-testid="chat-queue-edit-input"
              ></textarea>
            {:else}
              <p class="min-w-0 flex-1 whitespace-pre-wrap break-words line-clamp-3"><bdi>{item.text}</bdi></p>
            {/if}
          </div>
          {#if item.attachments.length}
            <p class="mt-1 flex flex-wrap gap-1 text-2xs text-faint">
              {#each item.attachments as name, index (index)}
                <span class="inline-flex items-center gap-1 font-mono"><Icon name="paperclip" size={11} />{name}</span>
              {/each}
            </p>
          {/if}
          {#if item.state === "interrupted"}
            <p class="mt-1 text-2xs text-danger" data-testid="chat-queue-reason">{i18n.t("chat.queue.interruptedReason")}</p>
          {:else if item.reason}
            <p class="mt-1 text-2xs text-danger" data-testid="chat-queue-reason"><bdi>{item.reason}</bdi></p>
          {/if}
          {#if changeable(item)}
            <div class="mt-1 flex justify-end gap-1">
              {#if editing === item.queueId}
                <button type="button" class="btn btn-sm btn-ghost" disabled={busy !== null} onclick={() => (editing = null)} data-testid="chat-queue-cancel">{i18n.t("chat.queue.cancel")}</button>
                <button type="button" class="btn btn-sm" disabled={busy !== null} onclick={() => void act(item, () => daemon.editQueued(projectId, item.queueId, editText))} data-testid="chat-queue-save">{i18n.t("chat.queue.save")}</button>
              {:else}
                <button type="button" class="btn btn-sm btn-ghost" disabled={busy !== null} onclick={() => startEdit(item)} data-testid="chat-queue-edit">{i18n.t("chat.queue.edit")}</button>
                <button type="button" class="btn btn-sm btn-ghost" disabled={busy !== null} onclick={() => void act(item, () => daemon.removeQueued(projectId, item.queueId))} data-testid="chat-queue-remove">{i18n.t("chat.queue.remove")}</button>
                {#if item.state === "failed" || item.state === "interrupted"}
                  <button type="button" class="btn btn-sm" disabled={busy !== null} onclick={() => void act(item, () => daemon.sendQueuedAgain(projectId, item.queueId))} data-testid="chat-queue-send-again">{i18n.t("chat.queue.sendAgain")}</button>
                {/if}
              {/if}
            </div>
          {/if}
        </li>
      {/each}
    </ol>
    {#if error}<p class="mt-1 px-1 text-2xs text-danger" role="alert">{error}</p>{/if}
  </section>
{/if}
