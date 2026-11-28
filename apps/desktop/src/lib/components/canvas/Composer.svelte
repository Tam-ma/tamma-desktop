<!--
  Main orc composer. Sending is a receipted command: the draft clears only on
  a committed receipt, and the message renders when the daemon's event lands.
-->
<script lang="ts">
  import Icon from "../primitives/Icon.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";

  const SEND_HINT = "⌘↵";
  let { placeholder = "Ask, steer, or command orc…" }: { placeholder?: string } = $props();
  const projectId = $derived(daemon.state.activeProjectId);
  const draft = $derived(ui.draftFor(projectId));
  let sending = $state(false);
  let error = $state<string | null>(null);

  async function send(): Promise<void> {
    const pid = projectId;
    const text = draft.trim();
    if (!pid || !text || sending) return;
    sending = true;
    error = null;
    try {
      const receipt = await daemon.sendOrc(text);
      if (receipt.state === "committed") ui.setDraft(pid, "");
      else error = receipt.reason ?? `not sent (${receipt.state})`;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      sending = false;
    }
  }

  function onKeydown(e: KeyboardEvent): void {
    if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
      e.preventDefault();
      void send();
    }
  }
</script>

<form
  class="shrink-0 border-t border-border bg-surface px-3 py-2.5"
  onsubmit={(e) => {
    e.preventDefault();
    void send();
  }}
  aria-label="Main orc composer"
>
  <div class="rounded-xl border border-border bg-bg focus-within:border-accent focus-within:ring-2 focus-within:ring-accent/20">
  <textarea
    class="block max-h-40 min-h-14 w-full resize-none rounded-t-xl bg-transparent px-3 pt-2.5 pb-1 text-sm placeholder:text-faint focus:outline-none"
    {placeholder}
    aria-label="Message orc"
    value={draft}
    oninput={(e) => projectId && ui.setDraft(projectId, e.currentTarget.value)}
    onkeydown={onKeydown}
    disabled={!projectId}
  ></textarea>
  <div class="flex items-center gap-1 px-1.5 pb-1.5 text-[11px] text-muted">
    <span class="flex size-7 items-center justify-center rounded-md text-faint" title="Attach files (coming with D5-6)" aria-hidden="true"><Icon name="paperclip" size={15} /></span>
    <span class="flex size-7 items-center justify-center rounded-md text-faint" title="Type @ to mention an agent" aria-hidden="true"><Icon name="at" size={15} /></span>
    <span class="flex size-7 items-center justify-center rounded-md text-faint" title="Type / for commands" aria-hidden="true"><Icon name="slash" size={15} /></span>
    {#if error}<span class="ml-1 truncate text-danger" role="alert">{error}</span>{/if}
    <span class="ml-auto hidden sm:inline"><span class="kbd">{SEND_HINT}</span> to send</span>
    <button
      type="submit"
      class="btn btn-sm btn-primary ml-1.5"
      disabled={!draft.trim() || sending || !projectId}
    ><Icon name="send" size={13} />{sending ? "Sending…" : "Send"}</button>
  </div>
  </div>
</form>
