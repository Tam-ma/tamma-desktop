<!--
  D5-5 PTY terminals in the dock. tammad owns the PTYs; this pane lists them,
  polls output with `pty.read` (cursor = epoch + offset) while visible, keeps
  a bounded scrollback ring and renders escapes as plain text (never
  interpreted). Writing needs the single-writer lease: the badge shows who
  holds it, Take Over asks tammad to fence the other writer out, and Release
  hands it back. A held lease is renewed at half its TTL.
-->
<script lang="ts">
  import { i18n, type MessageKey } from "../../i18n/i18n.svelte";
  import { untrack } from "svelte";
  import { decodeB64 } from "../../ipc/daemon-ops";
  import { daemon } from "../../stores/daemon.svelte";
  import { heldExpiresIn, leaseState, normalizeGrant, normalizeOutput, normalizeTerminals, ScrollbackRing, shouldRenew, stripAnsi, type LeaseGrant, type RingLine, type TerminalInfo } from "../../terminal/session";
  import Icon from "../primitives/Icon.svelte";

  const POLL_MS = 500;
  let terminals = $state<TerminalInfo[]>([]);
  let activeId = $state<string | null>(null);
  let lines = $state<RingLine[]>([]);
  let dropped = $state(0);
  let grants = $state<Record<string, LeaseGrant>>({});
  let error = $state<string | null>(null);
  let input = $state("");
  let now = $state(Date.now());
  let listError = $state<string | null>(null);

  const rings = new Map<string, { ring: ScrollbackRing; cursor: { epoch: string; offset: number } | null }>();
  const active = $derived(terminals.find((t) => t.id === activeId) ?? null);
  const grant = $derived(activeId ? (grants[activeId] ?? null) : null);
  const lease = $derived(active ? leaseState(active, grant, now) : "free");
  let frame = 0;
  let viewport = $state<HTMLElement | null>(null);

  function ringFor(id: string) {
    let r = rings.get(id);
    if (!r) {
      r = { ring: new ScrollbackRing(), cursor: null };
      rings.set(id, r);
    }
    return r;
  }

  async function refreshList(): Promise<void> {
    try {
      terminals = normalizeTerminals(await daemon.request("daemon_call", { op: { op: "pty_list" } }));
      listError = null;
      if (!terminals.some((t) => t.id === activeId)) activeId = terminals[0]?.id ?? null;
    } catch (e) {
      listError = e instanceof Error ? e.message : String(e);
    }
  }

  async function poll(): Promise<void> {
    now = Date.now();
    const id = activeId;
    if (!id) return;
    const r = ringFor(id);
    try {
      for (let i = 0; i < 4; i++) {
        const raw = await daemon.request("daemon_call", { op: r.cursor ? { op: "pty_read", terminal_id: id, cursor: r.cursor, max_bytes: 65_536 } : { op: "pty_read", terminal_id: id, max_bytes: 65_536 } });
        const page = normalizeOutput(raw, decodeB64);
        if (page.reset || (r.cursor && r.cursor.epoch !== page.epoch)) r.ring.clear();
        if (page.data) r.ring.append(stripAnsi(page.data));
        r.cursor = { epoch: page.epoch, offset: page.next };
        if (!page.more) break;
      }
      if (id === activeId) {
        const atBottom = !viewport || viewport.scrollHeight - viewport.scrollTop - viewport.clientHeight < 24;
        lines = r.ring.view();
        dropped = r.ring.dropped;
        if (atBottom) queueMicrotask(() => viewport && (viewport.scrollTop = viewport.scrollHeight));
      }
      const g = grants[id];
      if (g && shouldRenew(g, now)) await acquire(false, true);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }

  $effect(() => {
    untrack(() => void refreshList());
    const t = setInterval(() => void poll(), POLL_MS);
    return () => clearInterval(t);
  });
  $effect(() => {
    // Switching terminals shows that terminal's ring immediately.
    const id = activeId;
    if (!id) return;
    untrack(() => {
      const r = ringFor(id);
      lines = r.ring.view();
      dropped = r.ring.dropped;
      void poll();
    });
  });

  async function acquire(takeover: boolean, quiet = false): Promise<void> {
    const id = activeId;
    if (!id) return;
    if (!quiet) error = null;
    try {
      const g = normalizeGrant(await daemon.request("daemon_call", { op: { op: "pty_lease_acquire", terminal_id: id, takeover } }), Date.now());
      if (g) grants = { ...grants, [id]: g };
      await refreshList();
    } catch (e) {
      const ms = heldExpiresIn(e);
      const next = { ...grants };
      delete next[id];
      grants = next;
      if (!quiet) error = ms !== null ? i18n.t("terminal.heldByOther", { seconds: Math.ceil(ms / 1000) }) : e instanceof Error ? e.message : String(e);
    }
  }

  async function release(): Promise<void> {
    const id = activeId;
    if (!id) return;
    try {
      await daemon.request("daemon_call", { op: { op: "pty_lease_release", terminal_id: id } });
    } finally {
      const next = { ...grants };
      delete next[id];
      grants = next;
      await refreshList();
    }
  }

  async function spawn(): Promise<void> {
    error = null;
    try {
      await daemon.request("daemon_call", { op: { op: "pty_spawn", rows: 24, cols: 100 } });
      await refreshList();
      activeId = terminals.at(-1)?.id ?? activeId;
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }

  async function send(e: SubmitEvent): Promise<void> {
    e.preventDefault();
    const id = activeId;
    const g = id ? grants[id] : null;
    if (!id || !g || lease !== "mine") return;
    const data = `${input}\r`;
    input = "";
    try {
      await daemon.request("daemon_call", { op: { op: "pty_write", terminal_id: id, fence: g.fence, frame: ++frame, data } });
      await poll();
    } catch (err) {
      error = err instanceof Error ? err.message : String(err);
      await refreshList();
    }
  }

  const BADGE: Record<string, { key: MessageKey; cls: string }> = {
    mine: { key: "terminal.lease.mine", cls: "border-ok/40 bg-ok/10 text-ok" },
    other: { key: "terminal.lease.other", cls: "border-warn/40 bg-warn/10 text-warn" },
    free: { key: "terminal.lease.free", cls: "text-muted" },
    expired: { key: "terminal.lease.expired", cls: "border-warn/40 text-warn" },
  };
</script>

<div class="flex h-full min-h-0 flex-col" data-testid="terminal-pane">
  <div class="flex h-9 shrink-0 items-center gap-1 border-b border-line px-2" role="tablist" aria-label={i18n.t("dock.terminals")}>
    {#each terminals as t (t.id)}
      <button type="button" role="tab" aria-selected={activeId === t.id} class="flex h-7 max-w-48 items-center gap-1.5 rounded-md px-2 text-xs {activeId === t.id ? 'bg-raised text-fg' : 'text-muted hover:bg-hover'}" onclick={() => (activeId = t.id)} title={i18n.ltr(`${t.program} · ${t.cwdLabel}`)}>
        <Icon name="terminal" size={13} /><span class="truncate" dir="ltr">{t.program}</span>
        {#if t.exited}<span class="text-2xs text-faint">{i18n.t("terminal.exited")}</span>{/if}
      </button>
    {/each}
    <button type="button" class="icon-btn" aria-label={i18n.t("terminal.new")} title={i18n.t("terminal.new")} onclick={() => void spawn()}><Icon name="plus" size={15} /></button>
    {#if active}
      <span class="chip ms-auto !h-6 text-2xs {BADGE[lease]?.cls}" data-testid="lease-badge" data-lease={lease}><Icon name="key" size={11} />{BADGE[lease] ? i18n.t(BADGE[lease].key) : ""}</span>
      {#if lease === "mine"}
        <button type="button" class="btn btn-sm btn-ghost" onclick={() => void release()}>{i18n.t("terminal.release")}</button>
      {:else if lease === "other"}
        <button type="button" class="btn btn-sm" onclick={() => void acquire(true)}>{i18n.t("terminal.takeOver")}</button>
      {:else}
        <button type="button" class="btn btn-sm" onclick={() => void acquire(false)}>{i18n.t("terminal.acquire")}</button>
      {/if}
    {/if}
  </div>
  {#if listError}<p class="px-3 py-2 text-xs text-warn" role="alert">{i18n.t("terminal.unavailable", { reason: listError })}</p>{/if}
  {#if error}<p class="border-b border-line bg-warn/10 px-3 py-1 text-xs text-warn" role="alert" data-testid="terminal-error">{error}</p>{/if}
  {#if active}
    <div bind:this={viewport} class="min-h-0 flex-1 overflow-auto bg-bg px-3 py-2 font-mono text-xs leading-[1.45] whitespace-pre" role="log" dir="ltr" aria-label={i18n.t("terminal.output", { program: active.program })} data-testid="terminal-output">
      {#if dropped > 0}<div class="text-faint italic" dir="auto">{i18n.t("terminal.dropped", { count: dropped })}</div>{/if}
      {#each lines as l (l.id)}
        <div>{l.text || " "}</div>
      {/each}
    </div>
    <form class="flex shrink-0 items-center gap-2 border-t border-line px-2 py-1.5" onsubmit={send}>
      <span class="font-mono text-2xs text-faint">{active.cwdLabel}</span>
      <input class="field !h-7 flex-1 font-mono text-xs" bind:value={input} disabled={lease !== "mine" || active.exited} dir="ltr" placeholder={lease === "mine" ? i18n.t("terminal.inputPlaceholder") : i18n.t("terminal.inputLocked")} aria-label={i18n.t("terminal.input")} spellcheck="false" autocomplete="off" />
    </form>
  {:else if !listError}
    <div class="flex flex-1 flex-col items-center justify-center gap-2 text-xs text-muted"><Icon name="terminal" size={22} class="text-faint" />{i18n.t("terminal.empty")}</div>
  {/if}
</div>
