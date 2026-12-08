<!--
  Main message box (visual system §5.3): docked to the bottom of the conversation
  column, edge to edge across the centre pane under one top divider, and grows with its text. The draft clears on send. The local message and the
  durable event share a command id.

  Typing `/` opens the local command menu. `/usage-limits` is never sent: it
  opens an inline limits card above the box that closes when dismissed or on
  the next send.
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { MAX_RUN_TITLE_CHARS, MAX_RUN_SUMMARY_CHARS } from "../../brain/tamma-ai";
  import { tammaAi } from "../../brain/brain.svelte";
  import { startFailureMessage } from "../../ipc/transport";
  import { i18n } from "../../i18n/i18n.svelte";
  import TammaAiSentNotice from "../legal/TammaAiSentNotice.svelte";
  import Icon from "../primitives/Icon.svelte";
  import LimitsSnapshot from "../usage/LimitsSnapshot.svelte";
  import ComposerModelPicker from "./ComposerModelPicker.svelte";
  import { findModel } from "../../chat/model-picker";
  import { isMacPlatform } from "../../keybindings";
  import { daemon } from "../../stores/daemon.svelte";
  import { rolesPrompt } from "../../stores/rolesPrompt.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { formatProviderAccountLabel } from "../../usage/model";

  const SEND_HINT = typeof navigator !== "undefined" && isMacPlatform(navigator.userAgent) ? "⌘↵" : "Ctrl ↵";
  const COMMANDS = [{ name: "/usage-limits" }] as const;
  /** The box grows with its text up to this height, then scrolls. */
  const MAX_HEIGHT_PX = 240;
  let { placeholder }: { placeholder?: string } = $props();
  const projectId = $derived(daemon.chatProjectId);
  const draft = $derived(ui.draftFor(projectId));
  let sending = $state(false);
  let error = $state<string | null>(null);
  let menuIndex = $state(0);
  let menuDismissed = $state(false);
  let box = $state<HTMLTextAreaElement | null>(null);

  const quota = $derived(daemon.state.quota);
  const providerLabel = $derived.by(() => {
    const fromQuota = formatProviderAccountLabel(quota.provider, quota.account);
    if (fromQuota) return fromQuota;
    const active = daemon.activeAccount;
    if (active) {
      const fromActive = formatProviderAccountLabel(active.provider, active.account);
      if (fromActive) return fromActive;
    }
    return formatProviderAccountLabel(daemon.chatProvider, null);
  });
  // The model picked for this conversation; a pick whose account or model has gone sends with the project default.
  const modelPick = $derived.by(() => {
    const saved = ui.chatPickFor(projectId);
    return saved && findModel(daemon.modelCatalog, saved.instance_id, saved.model) ? saved : null;
  });

  // Grow with the text. Skipped where there is no layout to measure.
  function fit(): void {
    const el = box;
    if (!el) return;
    el.style.height = "auto";
    if (el.scrollHeight > 0) el.style.height = `${Math.min(el.scrollHeight, MAX_HEIGHT_PX)}px`;
  }
  $effect(() => {
    void draft;
    fit();
  });
  // Text re-wraps when the column changes width (pane drag, window resize), so re-measure then.
  $effect(() => {
    const el = box;
    if (!el || typeof ResizeObserver === "undefined") return;
    let width = -1;
    const observer = new ResizeObserver((entries) => {
      const next = entries[0]?.contentRect.width ?? width;
      if (next === width) return;
      width = next;
      fit();
    });
    observer.observe(el);
    return () => observer.disconnect();
  });

  function openCommands(): void {
    if (!projectId || draft) return;
    onInput("/");
    box?.focus();
  }

  const query = $derived(/^\/[\w-]*$/.test(draft.trim()) ? draft.trim().toLowerCase() : null);
  const matches = $derived(query === null || menuDismissed ? [] : COMMANDS.filter((c) => c.name.startsWith(query)));

  function runLocal(command: string): boolean {
    if (command !== "/usage-limits") return false;
    ui.usageCard = true;
    if (projectId) ui.setDraft(projectId, "");
    error = null;
    return true;
  }

  let consentFor = $state<string | null>(null);

  async function send(acceptConsent = false): Promise<void> {
    const pid = projectId;
    const text = draft.trim();
    if (!pid || !text || sending || session) return;
    if (runLocal(text.toLowerCase())) return;
    ui.usageCard = false;
    sending = true;
    error = null;
    try {
      await tammaAi.refresh();
      if (tammaAi.status?.enabled && [...text].length > MAX_RUN_TITLE_CHARS + MAX_RUN_SUMMARY_CHARS) {
        error = i18n.t("tammaAi.requestLength");
        return;
      }
      if (tammaAi.status?.enabled && !tammaAi.status.workflowConsent) {
        if (!acceptConsent || consentFor !== pid) {
          consentFor = pid;
          return;
        }
        await daemon.call({ op: "brain_workflow_consent" });
        if (tammaAi.status.signedIn && !tammaAi.status.registered) {
          await daemon.call({ op: "brain_device_register", label: "Tamma Desktop" });
        }
        await tammaAi.refresh();
      }
      consentFor = null;
      if (projectId !== pid || draft.trim() !== text) return;
      ui.setDraft(pid, "");
      await daemon.sendOrc(text, crypto.randomUUID(), modelPick);
    } catch (cause) {
      if (!ui.draftFor(pid)) ui.setDraft(pid, text);
      // No account is chosen for Chat yet: ask who does the work instead of showing an error.
      if (rolesPrompt.handle(cause, pid)) return;
      error = startFailureMessage(cause, i18n.t("chat.uncertain"));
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
  class="relative shrink-0"
  onsubmit={(e) => {
    e.preventDefault();
    void send();
  }}
  aria-label={i18n.t("chat.message")}
>
  {#if (consentFor && consentFor === projectId && tammaAi.status?.enabled && !tammaAi.status.workflowConsent) || ui.usageCard}
    <!-- Cards opened from the box sit above its divider, on the pane's 24 px gutters, and push the thread up rather than cover it. -->
    <div class="flex flex-col gap-2 px-6 pb-2" data-testid="composer-notices">
      {#if consentFor && consentFor === projectId && tammaAi.status?.enabled && !tammaAi.status.workflowConsent}
        <section class="card p-3 text-sm" aria-live="polite">
          <TammaAiSentNotice place="composer-consent" />
          <button class="btn btn-sm mt-2" type="button" disabled={sending || !draft.trim()} onclick={() => void send(true)} data-testid="composer-accept-send">{i18n.t("tammaAi.acceptSend")}</button>
        </section>
      {/if}
      {#if ui.usageCard}
        <section class="card p-3" aria-label="Usage limits snapshot" data-testid="usage-limits-card">
          <div class="mb-2 flex items-center gap-2">
            <Icon name="usage" size={14} class="text-faint" />
            <span class="text-[13px] font-semibold">Usage limits</span>
            <span class="font-mono text-2xs text-faint">/usage-limits</span>
            <button type="button" class="btn btn-sm btn-ghost ms-auto" onclick={() => ui.openUsage("limits")} data-testid="usage-card-open">Open full view</button>
            <button type="button" class="icon-btn" aria-label="Dismiss usage limits card" onclick={() => (ui.usageCard = false)} data-testid="usage-card-dismiss"><Icon name="x" size={14} /></button>
          </div>
          <div class="max-h-72 overflow-y-auto"><LimitsSnapshot showContext /></div>
        </section>
      {/if}
    </div>
  {/if}
  <!-- The box: docked to the bottom of the pane, edge to edge under one top divider. No outer
       radius, side border, shadow or gap; padding only around the text and the toolbar. -->
  <div class="relative w-full border-t border-line bg-surface px-3 transition-colors duration-150 focus-within:border-t-accent" data-testid="composer-box">
    {#if matches.length}
      <div class="pop-surface absolute inset-x-6 bottom-full z-10 mb-2 p-1" role="listbox" aria-label="Commands" data-testid="slash-menu">
        {#each matches as c, i (c.name)}
          <button
            type="button"
            role="option"
            aria-selected={i === menuIndex}
            data-testid="slash-command-{c.name.replace('/', '')}"
            class="flex w-full items-center gap-2 rounded-control px-2.5 py-1.5 text-start text-[13px] {i === menuIndex ? 'bg-active' : 'hover:bg-hover'}"
            onclick={() => runLocal(c.name)}
          >
            <span class="font-mono">{c.name}</span>
            <span class="truncate text-xs text-faint">{i18n.t("chat.limits")}</span>
          </button>
        {/each}
      </div>
    {/if}
      <textarea {...plainText}
        bind:this={box}
        id="workflow-composer"
        data-testid="composer-input"
        rows="1"
        class="block max-h-60 min-h-11 w-full resize-none bg-transparent px-3 pt-3 pb-1 text-sm leading-6 placeholder:text-faint focus:outline-none disabled:cursor-not-allowed"
        placeholder={placeholder ?? i18n.t("chat.message")}
        aria-label={i18n.t("chat.message")}
        value={draft}
        oninput={(e) => onInput(e.currentTarget.value)}
        onkeydown={onKeydown}
        disabled={!projectId}
      ></textarea>
      <div class="flex items-center gap-1 pb-2 text-2xs text-muted">
        <button type="button" class="icon-btn" aria-label="Commands" title={draft ? "Clear the message to use a command" : "Commands · type /"} disabled={!projectId || draft.length > 0} onclick={openCommands} data-testid="composer-commands"><Icon name="slash" size={15} /></button>
        <ComposerModelPicker {projectId} fallbackLabel={providerLabel || i18n.t("chat.chooseProvider")} disabled={!projectId || sending} />
        {#if error}<span class="ms-1 min-w-0 truncate text-danger" role="alert">{error}</span>{/if}
        <span class="ms-auto hidden shrink-0 sm:inline"><span class="kbd">{SEND_HINT}</span> to send</span>
        {#if session}<button class="btn btn-sm ms-1.5 shrink-0 !rounded-full" type="button" onclick={cancel} data-testid="composer-stop"><Icon name="stop" size={11} />{i18n.t("chat.stop")}</button>{/if}
        <button
          type="submit"
          class="ms-1.5 flex size-8 shrink-0 items-center justify-center rounded-full bg-accent text-on-accent transition-colors hover:bg-accent-2 disabled:cursor-not-allowed disabled:bg-raised disabled:text-faint"
          aria-label={sending ? i18n.t("chat.thinking") : i18n.t("chat.send")}
          aria-busy={sending}
          data-testid="composer-send"
          title="{i18n.t("chat.send")} · {SEND_HINT}"
          disabled={!draft.trim() || sending || !!session || !projectId}
        ><Icon name="arrowUp" size={16} stroke={2.25} /></button>
      </div>
  </div>
</form>
