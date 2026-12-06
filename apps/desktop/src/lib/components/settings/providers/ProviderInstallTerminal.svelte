<!--
  @component
  The install's terminal: the provider's installer runs in a daemon terminal the person watches
  and types into (a licence, terms or question the installer shows is theirs to answer). Streams
  output with `pty_read`, sends input with `pty_write`, and reports the exit code. When the
  terminal can't be read `maxFailures` times in a row, it stops following it and says so
  (`onLost`), rather than showing "Installing…" for ever.
-->
<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import { i18n } from "../../../i18n/i18n.svelte";
  import { decodeB64 } from "../../../ipc/daemon-ops";
  import { daemon } from "../../../stores/daemon.svelte";
  import {
    normalizeGrant,
    normalizeOutput,
    normalizeTerminals,
    ScrollbackRing,
    type LeaseGrant,
    type RingLine,
  } from "../../../terminal/session";
  import Icon from "../../primitives/Icon.svelte";
  import { plainText } from "../../../text-entry";

  let {
    terminalId,
    toolLabel,
    command,
    pollMs = 250,
    maxFailures = 12,
    onExit,
    onLost,
  }: {
    terminalId: string;
    toolLabel: string;
    command: string;
    pollMs?: number;
    /** Reads in a row that may fail before Tamma stops following the terminal. */
    maxFailures?: number;
    onExit: (exitCode: number | null) => void;
    /** Tamma stopped following the terminal; the reason is the last error. */
    onLost: (reason: string) => void;
  } = $props();

  let lines = $state<RingLine[]>([]);
  let running = $state(true);
  let inputText = $state("");
  let error = $state<string | null>(null);
  let viewport = $state<HTMLElement | null>(null);
  let grant: LeaseGrant | null = null;
  let frame = 0;
  let cursor: { epoch: string; offset: number } | null = null;
  let timer: ReturnType<typeof setInterval> | null = null;
  let busy = false;
  let destroyed = false;
  let failures = 0;
  const ring = new ScrollbackRing(1000, 256_000);

  function stop(): void {
    if (timer !== null) clearInterval(timer);
    timer = null;
  }

  async function pollOnce(): Promise<void> {
    if (busy || !running || destroyed) return;
    busy = true;
    try {
      for (let i = 0; i < 4; i++) {
        const page = normalizeOutput(
          await daemon.request("daemon_call", {
            op: cursor
              ? { op: "pty_read", terminal_id: terminalId, cursor, max_bytes: 32_768 }
              : { op: "pty_read", terminal_id: terminalId, max_bytes: 32_768 },
          }),
          decodeB64,
        );
        if (page.reset || (cursor && cursor.epoch !== page.epoch)) ring.clear();
        if (page.data) ring.append(page.data);
        cursor = { epoch: page.epoch, offset: page.next };
        if (!page.more) break;
      }
      lines = ring.view();
      queueMicrotask(() => {
        if (viewport) viewport.scrollTop = viewport.scrollHeight;
      });
      const info = normalizeTerminals(await daemon.request("daemon_call", { op: { op: "pty_list" } })).find(
        (t) => t.id === terminalId,
      );
      failures = 0;
      if (info?.exited) {
        running = false;
        stop();
        onExit(info.exitCode);
      }
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
      failures += 1;
      if (failures >= maxFailures && running) {
        running = false;
        stop();
        onLost(error);
      }
    } finally {
      busy = false;
    }
  }

  async function send(data: string): Promise<void> {
    if (!grant || !running || !data) return;
    try {
      await daemon.request("daemon_call", {
        op: { op: "pty_write", terminal_id: terminalId, fence: grant.fence, frame: ++frame, data },
      });
      await pollOnce();
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }

  async function submit(e: SubmitEvent): Promise<void> {
    e.preventDefault();
    const text = `${inputText}\r`;
    inputText = "";
    await send(text);
  }

  async function kill(): Promise<void> {
    try {
      await daemon.request("daemon_call", { op: { op: "pty_kill", terminal_id: terminalId } });
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
    await pollOnce();
  }

  onMount(() => {
    void (async () => {
      try {
        grant = normalizeGrant(
          await daemon.request("daemon_call", { op: { op: "pty_lease_acquire", terminal_id: terminalId, takeover: true } }),
          Date.now(),
        );
      } catch (e) {
        error = e instanceof Error ? e.message : String(e);
      }
      await pollOnce();
      if (running && !destroyed) timer = setInterval(() => void pollOnce(), pollMs);
    })();
  });

  onDestroy(() => {
    destroyed = true;
    stop();
  });
</script>

<div class="flex flex-col gap-2 rounded-lg border border-line bg-bg p-2.5" data-testid="provider-install-terminal" data-running={running}>
  <div class="flex flex-wrap items-center gap-2 text-2xs">
    <Icon name="terminal" size={13} class="text-faint" />
    <span class="font-medium text-fg">{i18n.t("provider.install.running", { tool: toolLabel })}</span>
    <code class="truncate font-mono text-faint" data-testid="provider-install-running-command">{command}</code>
    {#if running}
      <button type="button" class="btn btn-sm btn-ghost ms-auto !h-6 text-2xs" data-testid="provider-install-stop" onclick={() => void kill()}>
        {i18n.t("provider.install.stop")}
      </button>
    {/if}
  </div>
  <div
    bind:this={viewport}
    class="h-40 overflow-auto rounded-md border border-line bg-chrome px-2.5 py-2 font-mono text-xs leading-relaxed whitespace-pre-wrap text-fg"
    role="log"
    aria-label={i18n.t("provider.install.output", { tool: toolLabel })}
    data-testid="provider-install-output"
  >
    {#each lines as line (line.id)}
      <div>{line.text || " "}</div>
    {/each}
  </div>
  {#if running}
    <form class="flex items-center gap-1.5" onsubmit={(e) => void submit(e)}>
      <input
        {...plainText}
        type="text"
        class="field !h-7 flex-1 font-mono text-xs"
        aria-label={i18n.t("provider.install.input")}
        autocomplete="off"
        bind:value={inputText}
        data-testid="provider-install-input"
      />
      <button type="submit" class="btn btn-sm !h-7" data-testid="provider-install-send">{i18n.t("provider.install.send")}</button>
    </form>
  {/if}
  {#if error}<p class="text-xs text-danger" role="alert">{error}</p>{/if}
</div>
