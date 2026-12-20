<!--
  The project's chat queue above the message box (#976 A): what the person sent that Tamma has
  not read yet. A waiting message can be edited or removed until Tamma picks it up; one Tamma
  could not answer (it failed, or its reply was cut off) says why and can be sent again. A
  change still being typed when Tamma picks the message up is never lost: it stays, with the
  choice to send it as a new message. Keyboard focus follows each action, Escape leaves an
  edit, Cmd/Ctrl+Enter saves it, and what happens to a message is announced.
-->
<script lang="ts">
  import { tick } from "svelte";
  import { failureKey, STOPPED } from "../../chat/queue-failure";
  import { refusalText } from "../../chat/refusal";
  import { sendIds } from "../../chat/send-ids";
  import { plainText } from "../../text-entry";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { ChatModelPick } from "../../ipc/daemon-ops";
  import Icon from "../primitives/Icon.svelte";
  import { daemon, type QueuedMessage } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";

  let { projectId, pick, onEmpty }: {
    projectId: string;
    /** The model picked in the message box, for an edit sent as a new message. */
    pick: ChatModelPick | null;
    /** Nothing here is left to hold the keyboard focus. */
    onEmpty: () => void;
  } = $props();

  const items = $derived(daemon.chatQueues[projectId] ?? []);
  const edit = $derived(ui.queueEdits[projectId]);
  // Only messages that wait are held up by a pause.
  const pause = $derived(items.some((i) => i.state === "waiting") ? daemon.chatPauses[projectId] : undefined);
  // Tamma was quicker: the message being edited is picked up, or has left the queue already.
  const late = $derived.by(() => {
    if (!edit || !daemon.chatQueues[projectId]) return false;
    const item = items.find((i) => i.queueId === edit.queueId);
    return !item || item.state === "picked";
  });
  let busy = $state(false);
  let error = $state<string | null>(null);
  let announcement = $state("");
  let root = $state<HTMLElement | null>(null);

  const STATE_KEY = {
    waiting: "chat.queue.waiting",
    picked: "chat.queue.picked",
    failed: "chat.queue.failed",
    interrupted: "chat.queue.interrupted",
  } as const;
  const stateText = (item: QueuedMessage) =>
    i18n.t(item.state === "failed" && item.failure === STOPPED ? "chat.queue.stopped" : STATE_KEY[item.state]);

  /** The message as a button or an announcement names it. */
  function nameOf(item: QueuedMessage): string {
    const text = item.text.replace(/\s+/g, " ").trim() || item.attachments.join(", ");
    const chars = [...text];
    return chars.length > 60 ? `${chars.slice(0, 60).join("")}…` : text;
  }
  const named = (action: string, item: QueuedMessage) => i18n.t("chat.queue.named", { action, message: nameOf(item) });

  // Says what happened to each message since the queue was last read; nothing for the first read.
  let known: Map<string, QueuedMessage["state"]> | null = null;
  $effect(() => {
    if (!daemon.chatQueues[projectId]) return;
    const before = known;
    known = new Map(items.map((i) => [i.queueId, i.state]));
    const changed = before ? items.filter((i) => before.get(i.queueId) !== i.state) : [];
    if (changed.length) announcement = changed.map((i) => named(stateText(i), i)).join(". ");
  });

  // An edit that changed nothing has nothing to lose.
  $effect(() => {
    if (late && edit && (!edit.text.trim() || edit.text.trim() === edit.original.trim())) {
      // Given up: what it sent unanswered is too, and the same words later are a new message.
      sendIds.forget(`${projectId}:edit`);
      delete ui.queueEdits[projectId];
    }
  });
  // "Too late" replaces whatever was said about the change before.
  $effect(() => {
    if (late) error = null;
  });
  // The typing goes on where it was when the box moves under the queue.
  let typing = false;
  $effect(() => {
    if (late && typing) void focusOn("[data-testid=chat-queue-edit-input]");
  });

  async function focusOn(selector: string, within: ParentNode | null = root): Promise<void> {
    await tick();
    (within ?? root)?.querySelector<HTMLElement>(selector)?.focus();
  }

  /** Focuses the Edit button of the first message, from `index` on and then before it, that has one. */
  async function focusNear(index: number): Promise<void> {
    await tick();
    const rows = [...(root?.querySelectorAll("[data-testid=chat-queue-item]") ?? [])];
    const near = [...rows.slice(index), ...rows.slice(0, index).reverse()];
    const button = near.map((row) => row.querySelector<HTMLElement>("[data-testid=chat-queue-edit]")).find(Boolean);
    if (button) button.focus();
    else onEmpty();
  }

  /** Runs one change; returns whether it was made. The reason it was not stays on screen. */
  async function act(run: () => Promise<void>, fallback: string): Promise<boolean> {
    busy = true;
    error = null;
    try {
      await run();
      return true;
    } catch (cause) {
      error = refusalText(cause, fallback);
      await daemon.loadQueue(projectId).catch(() => {});
      return false;
    } finally {
      busy = false;
    }
  }

  function startEdit(item: QueuedMessage): void {
    // What was on screen with the queue the person clicked in: the change answers nothing that
    // came after, nor what came while they type.
    const seen = daemon.queueSeen[projectId];
    ui.queueEdits[projectId] = { queueId: item.queueId, original: item.text, text: item.text, files: item.attachments, ...(seen ? { seen } : {}) };
    error = null;
    void focusOn("[data-testid=chat-queue-edit-input]");
  }

  function cancelEdit(index: number): void {
    delete ui.queueEdits[projectId];
    void focusNear(index);
  }

  async function save(item: QueuedMessage, index: number): Promise<void> {
    if (!edit || busy) return;
    const { text, seen } = edit;
    if (!(await act(() => daemon.editQueued(projectId, item.queueId, text, seen), i18n.t("chat.queue.changeFailed")))) return;
    delete ui.queueEdits[projectId];
    announcement = named(i18n.t("chat.queue.saved"), item);
    await focusNear(index);
  }

  async function remove(item: QueuedMessage, index: number): Promise<void> {
    if (!(await act(() => daemon.removeQueued(projectId, item.queueId), i18n.t("chat.queue.changeFailed")))) return;
    announcement = named(i18n.t("chat.queue.removed"), item);
    await focusNear(index);
  }

  async function sendAgain(item: QueuedMessage, index: number): Promise<void> {
    if (await act(() => daemon.sendQueuedAgain(projectId, item.queueId), i18n.t("chat.queue.changeFailed"))) await focusNear(index);
  }

  async function sendEdit(): Promise<void> {
    const text = edit?.text.trim();
    if (!text || busy) return;
    const sent = await act(
      () => sendIds.send(`${projectId}:edit`, JSON.stringify([text, pick]), (id) => daemon.enqueueChat(text, id, pick, null, projectId)),
      i18n.t("chat.uncertain"),
    );
    if (sent) discardEdit();
  }

  function discardEdit(): void {
    sendIds.forget(`${projectId}:edit`);
    typing = false;
    error = null;
    delete ui.queueEdits[projectId];
    onEmpty();
  }

  function onEditKey(e: KeyboardEvent, confirm: () => void, cancel?: () => void): void {
    if (e.isComposing) return;
    if (e.key === "Escape" && cancel) {
      e.preventDefault();
      e.stopPropagation();
      cancel();
    } else if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
      e.preventDefault();
      confirm();
    }
  }

  const changeable = (item: QueuedMessage) => item.state !== "picked";
</script>

{#snippet editor(confirm: () => void, cancel?: () => void)}
  <textarea {...plainText}
    class="min-h-8 w-full resize-y rounded-control border border-line bg-surface px-2 py-1 text-sm"
    aria-label={i18n.t("chat.queue.edit")}
    value={edit?.text ?? ""}
    oninput={(e) => { const typed = e.currentTarget.value; if (ui.queueEdits[projectId]) ui.queueEdits[projectId].text = typed; }}
    onkeydown={(e) => onEditKey(e, confirm, cancel)}
    onfocus={() => (typing = true)}
    onblur={(e) => { if (e.currentTarget.isConnected) typing = false; }}
    data-testid="chat-queue-edit-input"
  ></textarea>
{/snippet}

<div bind:this={root} class={items.length || late || error ? "px-6 pb-2" : ""}>
<p class="sr-only" aria-live="polite" data-testid="chat-queue-announcement">{announcement}</p>
{#if items.length > 0 || late || error}
  <section class="card p-2 text-sm" aria-label={i18n.t("chat.queue.label")} data-testid="chat-queue">
    <h2 class="px-1 pb-1 text-2xs font-semibold text-muted">{i18n.t("chat.queue.label")}</h2>
    <!-- A long queue scrolls inside its card, so it never takes the thread's place. -->
    <ol class="flex max-h-72 flex-col gap-1 overflow-y-auto" data-testid="chat-queue-list">
      {#each items as item, index (item.queueId)}
        <li class="shrink-0 rounded-control border border-line bg-surface-2 px-2 py-1.5" data-testid="chat-queue-item" data-state={item.state}>
          <div class="flex items-start gap-2">
            <span
              class="mt-0.5 shrink-0 rounded-full px-1.5 text-2xs {item.state === 'failed' || item.state === 'interrupted' ? 'bg-danger/10 text-danger' : 'bg-accent/10 text-accent'}"
              data-testid="chat-queue-state"
            >{stateText(item)}</span>
            {#if edit?.queueId === item.queueId && !late}
              {@render editor(() => void save(item, index), () => cancelEdit(index))}
            {:else}
              <p class="min-w-0 flex-1 whitespace-pre-wrap break-words line-clamp-3"><bdi>{item.text}</bdi></p>
            {/if}
          </div>
          {#if item.attachments.length}
            <p class="mt-1 flex flex-wrap gap-1 text-2xs text-faint">
              {#each item.attachments as name, n (n)}
                <span class="inline-flex items-center gap-1 font-mono"><Icon name="paperclip" size={11} />{name}</span>
              {/each}
            </p>
          {/if}
          {#if item.state === "interrupted"}
            <p class="mt-1 text-2xs text-danger" data-testid="chat-queue-reason">{i18n.t("chat.queue.interruptedReason")}</p>
          {:else if item.state === "failed"}
            <p class="mt-1 text-2xs text-danger" data-testid="chat-queue-reason">{i18n.t(failureKey(item.failure))}</p>
          {/if}
          {#if item.started && item.state !== "picked"}
            <p class="mt-1 text-2xs text-muted" data-testid="chat-queue-started">{i18n.t("chat.queue.started")}</p>
          {/if}
          {#if changeable(item)}
            <div class="mt-1 flex justify-end gap-1">
              {#if edit?.queueId === item.queueId}
                <button type="button" class="btn btn-sm btn-ghost" disabled={busy} aria-label={named(i18n.t("chat.queue.cancel"), item)} onclick={() => cancelEdit(index)} data-testid="chat-queue-cancel">{i18n.t("chat.queue.cancel")}</button>
                <button type="button" class="btn btn-sm" disabled={busy} aria-label={named(i18n.t("chat.queue.save"), item)} onclick={() => void save(item, index)} data-testid="chat-queue-save">{i18n.t("chat.queue.save")}</button>
              {:else}
                <!-- One edit at a time: opening another would drop what is typed. -->
                <button type="button" class="btn btn-sm btn-ghost" disabled={busy || edit !== undefined} aria-label={named(i18n.t("chat.queue.edit"), item)} onclick={() => startEdit(item)} data-testid="chat-queue-edit">{i18n.t("chat.queue.edit")}</button>
                <button type="button" class="btn btn-sm btn-ghost" disabled={busy} aria-label={named(i18n.t("chat.queue.remove"), item)} onclick={() => void remove(item, index)} data-testid="chat-queue-remove">{i18n.t("chat.queue.remove")}</button>
                {#if item.state === "failed" || item.state === "interrupted"}
                  <button type="button" class="btn btn-sm" disabled={busy} aria-label={named(i18n.t("chat.queue.sendAgain"), item)} onclick={() => void sendAgain(item, index)} data-testid="chat-queue-send-again">{i18n.t("chat.queue.sendAgain")}</button>
                {/if}
              {/if}
            </div>
          {/if}
        </li>
      {/each}
    </ol>
    {#if pause}
      <div class="mt-1 flex items-center gap-2 rounded-control border border-warn/40 p-2" data-testid="chat-queue-paused">
        <p class="min-w-0 flex-1 text-2xs text-warn" role="status">
          {i18n.t("chat.queue.paused")} {i18n.t(failureKey(pause.failure))} {i18n.t(pause.resumesItself ? "chat.queue.pausedItself" : "chat.queue.pausedPerson")}
        </p>
        <button type="button" class="btn btn-sm shrink-0" disabled={busy} onclick={() => void act(() => daemon.resumeQueue(projectId), i18n.t("chat.queue.resumeFailed"))} data-testid="chat-queue-resume">{i18n.t("chat.queue.resume")}</button>
      </div>
    {/if}
    {#if late}
      <div class="mt-1 flex flex-col gap-1 rounded-control border border-warn/40 p-2" data-testid="chat-queue-late-edit">
        <p class="text-2xs text-warn" role="alert">{i18n.t("chat.queue.editLate")}</p>
        {#if edit?.files.length}
          <p class="text-2xs text-muted">{i18n.t("chat.queue.editFiles", { files: edit.files.join(", ") })}</p>
        {/if}
        {@render editor(() => void sendEdit())}
        <div class="flex justify-end gap-1">
          <button type="button" class="btn btn-sm btn-ghost" disabled={busy} onclick={discardEdit} data-testid="chat-queue-discard-edit">{i18n.t("chat.queue.discardEdit")}</button>
          <button type="button" class="btn btn-sm" disabled={busy || !edit?.text.trim()} onclick={() => void sendEdit()} data-testid="chat-queue-send-edit">{i18n.t("chat.queue.sendEdit")}</button>
        </div>
      </div>
    {/if}
    {#if error}
      <div class="mt-1 flex items-center gap-1 px-1 text-2xs text-danger">
        <p class="min-w-0" role="alert">{error}</p>
        <button type="button" class="icon-btn shrink-0" aria-label={i18n.t("chat.queue.dismiss")} onclick={() => (error = null)} data-testid="chat-queue-dismiss-error"><Icon name="x" size={12} /></button>
      </div>
    {/if}
  </section>
{/if}
</div>
