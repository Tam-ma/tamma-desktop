<!--
  Main orc composer. Sending is a receipted command: the draft clears only on
  a committed receipt, and the message renders when the daemon's event lands.
-->
<script lang="ts">
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";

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
  class="shrink-0 border-t border-border bg-surface p-2"
  onsubmit={(e) => {
    e.preventDefault();
    void send();
  }}
  aria-label="Main orc composer"
>
  <textarea
    class="block max-h-40 min-h-14 w-full resize-y rounded-md border border-border bg-bg px-3 py-2 text-sm placeholder:text-muted focus:border-accent focus:outline-none"
    {placeholder}
    aria-label="Message orc"
    value={draft}
    oninput={(e) => projectId && ui.setDraft(projectId, e.currentTarget.value)}
    onkeydown={onKeydown}
    disabled={!projectId}
  ></textarea>
  <div class="mt-1.5 flex items-center gap-2 text-[11px] text-muted">
    <span>＋ Attach · @ mention · / commands</span>
    {#if error}<span class="text-danger" role="alert">{error}</span>{/if}
    <span class="ml-auto">⌘↵ send</span>
    <button
      type="submit"
      class="rounded-md bg-accent px-3 py-1 text-xs font-semibold text-bg disabled:opacity-40"
      disabled={!draft.trim() || sending || !projectId}
    >Send</button>
  </div>
</form>
