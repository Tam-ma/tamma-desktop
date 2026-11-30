<!--
  The assistant persists both sides of the conversation. Its events populate the transcript.

  Typing `/` opens the local command menu. `/usage-limits` never reaches orc:
  it opens an inline Limits snapshot card above the composer that closes when
  dismissed or on the next send.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import Icon from "../primitives/Icon.svelte";
  import LimitsSnapshot from "../usage/LimitsSnapshot.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";

  const SEND_HINT = "⌘↵";
  const COMMANDS = [{ name: "/usage-limits" }] as const;
  let { placeholder }: { placeholder?: string } = $props();
  const projectId = $derived(daemon.chatProjectId);
  const draft = $derived(ui.draftFor(projectId));
  let sending = $state(false);
  let error = $state<string | null>(null);
  let menuIndex = $state(0);
  let menuDismissed = $state(false);

  const query = $derived(/^\/[\w-]*$/.test(draft.trim()) ? draft.trim().toLowerCase() : null);
  const matches = $derived(query === null || menuDismissed ? [] : COMMANDS.filter((c) => c.name.startsWith(query)));

  function runLocal(command: string): boolean {
    if (command !== "/usage-limits") return false;
    ui.usageCard = true;
    if (projectId) ui.setDraft(projectId, "");
    error = null;
    return true;
  }

  async function send(): Promise<void> {
    const pid = projectId;
    const text = draft.trim();
    if (!pid || !text || sending || session) return;
    if (runLocal(text.toLowerCase())) return;
    ui.usageCard = false;
    sending = true;
    error = null;
    try {
      await daemon.sendOrc(text);
      if (ui.draftFor(pid).trim() === text) ui.setDraft(pid, "");
    } catch {
      error = i18n.t("chat.uncertain");
    } finally {
      sending = false;
    }
  }

  const session = $derived(projectId ? daemon.chatSessions[projectId] : undefined);
  async function cancel() {
    if (!session) return;
    try {
      await daemon.request("daemon_call", { op: { op: "provider_turn_cancel", turn_id: session } });
    } catch {
      error = i18n.t("chat.cancelFailed");
    }
  }

  function onKeydown(e: KeyboardEvent): void {
    if (matches.length) {
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        menuIndex = (menuIndex + (e.key === "ArrowDown" ? 1 : matches.length - 1)) % matches.length;
        return;
      }
      if ((e.key === "Enter" && !e.shiftKey) || e.key === "Tab") {
        e.preventDefault();
        const pick = matches[menuIndex] ?? matches[0];
        if (pick) runLocal(pick.name);
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        menuDismissed = true;
        return;
      }
    }
    if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
      e.preventDefault();
      void send();
    }
  }

  function onInput(value: string): void {
    if (!projectId) return;
    ui.setDraft(projectId, value);
    menuDismissed = false;
    menuIndex = 0;
  }
</script>

<form
  class="relative shrink-0 border-t border-border bg-bg px-3 py-2.5"
  onsubmit={(e) => {
    e.preventDefault();
    void send();
  }}
  aria-label={i18n.t("chat.message")}
>
  {#if ui.usageCard}
    <section class="mb-2 rounded-xl border border-border bg-surface-2 p-3" aria-label="Usage limits snapshot" data-testid="usage-limits-card">
      <div class="mb-2 flex items-center gap-2">
        <Icon name="usage" size={14} class="text-accent" />
        <span class="text-[12.5px] font-semibold">Usage limits</span>
        <span class="font-mono text-[11px] text-faint">/usage-limits</span>
        <button type="button" class="btn btn-sm btn-ghost ml-auto" onclick={() => ui.openUsage("limits")}>Open full view</button>
        <button type="button" class="icon-btn" aria-label="Dismiss usage limits card" onclick={() => (ui.usageCard = false)}><Icon name="x" size={14} /></button>
      </div>
      <div class="max-h-72 overflow-y-auto"><LimitsSnapshot showContext /></div>
    </section>
  {/if}
  {#if matches.length}
    <div class="absolute right-3 bottom-full left-3 mb-1 rounded-xl border border-border bg-pop p-1 shadow-[var(--shadow-pop)]" role="listbox" aria-label="Commands" data-testid="slash-menu">
      {#each matches as c, i (c.name)}
        <button
          type="button"
          role="option"
          aria-selected={i === menuIndex}
          class="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[12.5px] {i === menuIndex ? 'bg-active' : 'hover:bg-hover'}"
          onclick={() => runLocal(c.name)}
        >
          <span class="font-mono text-accent-2">{c.name}</span>
          <span class="truncate text-[11.5px] text-faint">{i18n.t("chat.limits")}</span>
        </button>
      {/each}
    </div>
  {/if}
  <div class="rounded-xl border border-border bg-surface focus-within:border-accent/70 focus-within:ring-2 focus-within:ring-accent/15">
  <textarea
    id="workflow-composer"
    class="block max-h-40 min-h-14 w-full resize-none rounded-t-xl bg-transparent px-3 pt-2.5 pb-1 text-sm placeholder:text-faint focus:outline-none"
    placeholder={placeholder ?? i18n.t("chat.message")}
    aria-label={i18n.t("chat.message")}
    value={draft}
    oninput={(e) => onInput(e.currentTarget.value)}
    onkeydown={onKeydown}
    disabled={!projectId}
  ></textarea>
  <div class="flex items-center gap-1 px-1.5 pb-1.5 text-[11px] text-muted">
    <span class="flex size-7 items-center justify-center rounded-md text-faint" title="Attach files (coming with D5-6)" aria-hidden="true"><Icon name="paperclip" size={15} /></span>
    <span class="flex size-7 items-center justify-center rounded-md text-faint" title="Type @ to mention an agent" aria-hidden="true"><Icon name="at" size={15} /></span>
    <span class="flex size-7 items-center justify-center rounded-md text-faint" title="Type / for commands" aria-hidden="true"><Icon name="slash" size={15} /></span>
    {#if error}<span class="ml-1 truncate text-danger" role="alert">{error}</span>{/if}
    <span class="ml-auto hidden sm:inline"><span class="kbd">{SEND_HINT}</span> to send</span>
    {#if session}<button class="btn btn-sm" type="button" onclick={cancel}>{i18n.t("chat.stop")}</button>{/if}
    <button
      type="submit"
      class="btn btn-sm btn-primary ml-1.5"
      disabled={!draft.trim() || sending || !!session || !projectId}
    ><Icon name="send" size={13} />{sending ? i18n.t("chat.thinking") : i18n.t("chat.send")}</button>
  </div>
  </div>
</form>
