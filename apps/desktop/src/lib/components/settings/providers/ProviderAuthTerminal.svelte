<!--
  Embedded interactive sign-in terminal for CLI providers (modeled on T3 Code's
  ProviderAuthTerminal). Runs the CLI's own login command inside a daemon-owned
  PTY (`provider.account.login.terminal`), streams output via `pty_read`, sends
  interactive keystrokes via `pty_write`, detects safe browser sign-in links and
  device codes, and triggers status re-verification on exit.
-->
<script lang="ts">
  import { i18n } from "../../../i18n/i18n.svelte";
  import { onDestroy, onMount } from "svelte";
  import { arr, decodeB64, obj } from "../../../ipc/daemon-ops";
  import { daemon } from "../../../stores/daemon.svelte";
  import {
    normalizeGrant,
    normalizeOutput,
    normalizeTerminal,
    normalizeTerminals,
    ScrollbackRing,
    stripAnsi,
    type LeaseGrant,
    type RingLine,
  } from "../../../terminal/session";
  import { safeUserCode, safeVerificationUri } from "../../../usage/provider-setup";
  import Icon from "../../primitives/Icon.svelte";

  let {
    instanceId,
    driverLabel,
    loginCommandDisplay,
    pollMs = 250,
    onExit,
    onCancel,
  }: {
    instanceId: string;
    driverLabel: string;
    loginCommandDisplay: string;
    pollMs?: number;
    onExit?: (exitCode: number | null) => void;
    onCancel?: () => void;
  } = $props();

  let terminalId = $state<string | null>(null);
  let commandText = $state("");
  let lines = $state<RingLine[]>([]);
  let grant = $state<LeaseGrant | null>(null);
  let inputText = $state("");
  let phase = $state<"starting" | "running" | "exited" | "error">("starting");
  let exitCode = $state<number | null>(null);
  let error = $state<string | null>(null);
  let verificationUrl = $state<string | null>(null);
  let userCode = $state<string | null>(null);
  let viewport = $state<HTMLElement | null>(null);

  const ring = new ScrollbackRing(1000, 256_000);
  let cursor: { epoch: string; offset: number } | null = null;
  let frame = 0;
  let timer: ReturnType<typeof setInterval> | null = null;
  let destroyed = false;
  let polling = false;

  const SENSITIVE_URL_KEYS = new Set([
    "code",
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "secret",
    "client_secret",
    "password",
    "api_key",
    "key",
  ]);

  function extractSafeLink(text: string): string | null {
    const match = text.match(/https?:\/\/[^\s"'<>`]+/i);
    if (!match) return null;
    const raw = match[0].replace(/[.,;:)\]}]+$/, "");
    const safe = safeVerificationUri(raw);
    if (!safe) return null;
    try {
      const u = new URL(safe);
      for (const k of u.searchParams.keys()) {
        if (SENSITIVE_URL_KEYS.has(k.toLowerCase())) return null;
      }
      return u.toString();
    } catch {
      return null;
    }
  }

  function extractCode(text: string): string | null {
    for (const token of text.split(/\s+/)) {
      const cleaned = token.replace(/^[^A-Za-z0-9]+|[^A-Za-z0-9]+$/g, "");
      if (!cleaned.includes("-")) continue;
      const parts = cleaned.split("-");
      if (
        parts.length >= 2 &&
        parts.length <= 3 &&
        parts.every((p) => p.length >= 3 && p.length <= 8 && /^[A-Z0-9]+$/.test(p)) &&
        /[A-Z]/.test(cleaned)
      ) {
        return safeUserCode(cleaned);
      }
    }
    return null;
  }

  function scanLinesForAuthHints(chunk: string): void {
    for (const rawLine of stripAnsi(chunk).split(/\r?\n/)) {
      if (!verificationUrl) {
        const url = extractSafeLink(rawLine);
        if (url) verificationUrl = url;
      }
      if (!userCode) {
        const code = extractCode(rawLine);
        if (code) userCode = code;
      }
    }
  }

  function stopPolling(): void {
    if (timer !== null) {
      clearInterval(timer);
      timer = null;
    }
  }

  async function pollOnce(): Promise<void> {
    const id = terminalId;
    if (!id || destroyed || polling || phase !== "running") return;
    polling = true;
    try {
      if (grant && Date.now() - grant.acquiredAt > grant.ttlMs / 2) {
        const renewed = normalizeGrant(await daemon.request("daemon_call", {
          op: { op: "pty_lease_acquire", terminal_id: id },
        }), Date.now());
        if (renewed && renewed.fence !== grant.fence) frame = 0;
        grant = renewed;
      }
      for (let i = 0; i < 4; i++) {
        const raw = await daemon.request("daemon_call", {
          op: cursor
            ? { op: "pty_read", terminal_id: id, cursor, max_bytes: 32_768 }
            : { op: "pty_read", terminal_id: id, max_bytes: 32_768 },
        });
        const page = normalizeOutput(raw, decodeB64);
        if (page.reset || (cursor && cursor.epoch !== page.epoch)) ring.clear();
        if (page.data) {
          ring.append(page.data);
          scanLinesForAuthHints(page.data);
        }
        cursor = { epoch: page.epoch, offset: page.next };
        if (!page.more) break;
      }
      lines = ring.view();
      queueMicrotask(() => {
        if (viewport) viewport.scrollTop = viewport.scrollHeight;
      });

      const listRaw = await daemon.request("daemon_call", { op: { op: "pty_list" } });
      const info = normalizeTerminals(listRaw).find((t) => t.id === id);
      if (info?.exited) {
        exitCode = info.exitCode;
        phase = "exited";
        stopPolling();
        onExit?.(info.exitCode);
      }
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      polling = false;
    }
  }

  async function start(): Promise<void> {
    phase = "starting";
    error = null;
    try {
      const raw = await daemon.request("daemon_call", {
        op: { op: "provider_login_terminal_start", instance_id: instanceId, rows: 22, cols: 88 },
      });
      const o = obj(raw);
      const info = normalizeTerminal(o["terminal"]);
      if (!info) {
        throw new Error(i18n.t("providers.terminal.startFailed"));
      }
      const cmdArr = arr(o["command"]).filter((x): x is string => typeof x === "string");
      commandText = cmdArr.length > 0 ? cmdArr.join(" ") : loginCommandDisplay;
      terminalId = info.id;
      if (destroyed) {
        await daemon.request("daemon_call", { op: { op: "pty_kill", terminal_id: info.id } });
        return;
      }

      const leaseRaw = await daemon.request("daemon_call", {
        op: { op: "pty_lease_acquire", terminal_id: info.id, takeover: true },
      });
      grant = normalizeGrant(leaseRaw, Date.now());
      phase = "running";
      await pollOnce();
      if (!destroyed && phase === "running") {
        timer = setInterval(() => void pollOnce(), pollMs);
      }
    } catch (e) {
      phase = "error";
      error = e instanceof Error ? e.message : String(e);
    }
  }

  async function writeRaw(data: string): Promise<void> {
    const id = terminalId;
    const g = grant;
    if (!id || !g || phase !== "running" || !data) return;
    try {
      await daemon.request("daemon_call", {
        op: { op: "pty_write", terminal_id: id, fence: g.fence, frame: ++frame, data },
      });
      await pollOnce();
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    }
  }

  async function submitInput(e: SubmitEvent): Promise<void> {
    e.preventDefault();
    const payload = `${inputText}\r`;
    inputText = "";
    await writeRaw(payload);
  }

  async function openSignInLink(): Promise<void> {
    if (!verificationUrl) return;
    try {
      await daemon.request("open_externally", { target: { kind: "url", url: verificationUrl } });
    } catch {
      // Fallback for plain browser environments.
      window.open(verificationUrl, "_blank", "noopener,noreferrer");
    }
  }

  async function cancelTerminal(): Promise<void> {
    stopPolling();
    const id = terminalId;
    if (id && phase === "running") {
      try {
        await daemon.request("daemon_call", { op: { op: "pty_kill", terminal_id: id } });
      } catch {
        // Best-effort cleanup.
      }
    }
    onCancel?.();
  }

  onMount(() => {
    commandText = loginCommandDisplay;
    void start();
  });

  onDestroy(() => {
    destroyed = true;
    stopPolling();
    const id = terminalId;
    if (id && phase !== "exited") {
      void daemon.request("daemon_call", { op: { op: "pty_kill", terminal_id: id } }).catch(() => {});
    }
  });
</script>

<div
  class="flex flex-col gap-2 rounded-lg border border-line bg-bg p-2.5"
  data-testid="provider-auth-terminal"
  data-phase={phase}
>
  <div class="flex flex-wrap items-center gap-2 text-2xs">
    <Icon name="terminal" size={13} class="text-faint" />
    <span class="font-medium text-fg">{i18n.t("providers.terminal.title", { provider: driverLabel })}</span>
    <code class="truncate font-mono text-faint" dir="ltr">{commandText || loginCommandDisplay}</code>
    <div class="ms-auto flex items-center gap-1.5">
      {#if phase === "running"}
        <button
          type="button"
          class="btn btn-sm !h-6 text-2xs"
          title={i18n.t("providers.terminal.sendEnter")}
          onclick={() => void writeRaw("\r")}
        >
          <kbd>Enter</kbd>
        </button>
        <button
          type="button"
          class="btn btn-sm !h-6 text-2xs"
          title={i18n.t("providers.terminal.sendInterrupt")}
          onclick={() => void writeRaw("\u0003")}
        >
          <kbd>Ctrl+C</kbd>
        </button>
      {/if}
      <button type="button" class="btn btn-sm btn-ghost !h-6 text-2xs" onclick={() => void cancelTerminal()}>
        {phase === "running" ? i18n.t("common.cancel") : i18n.t("common.close")}
      </button>
    </div>
  </div>

  {#if verificationUrl || userCode}
    <div class="flex flex-wrap items-center gap-2 rounded-md border border-accent/35 bg-surface-2 px-2.5 py-1.5 text-xs">
      {#if userCode}
        <span class="text-muted">{i18n.t("providers.terminal.code")}</span>
        <code class="select-all rounded bg-bg px-1.5 py-0.5 font-mono font-semibold text-fg" data-testid="auth-device-code">
          {userCode}
        </code>
      {/if}
      {#if verificationUrl}
        <button
          type="button"
          class="btn btn-sm btn-primary !h-6 text-2xs"
          data-testid="auth-open-browser"
          onclick={() => void openSignInLink()}
        >
          <Icon name="external" size={11} />{i18n.t("providers.terminal.openPage")}
        </button>
      {/if}
    </div>
  {/if}

  <div
    bind:this={viewport}
    class="h-44 overflow-auto rounded-md border border-line bg-chrome px-2.5 py-2 font-mono text-xs leading-relaxed whitespace-pre-wrap text-fg"
    role="log"
    dir="ltr"
    aria-label={i18n.t("providers.terminal.output", { provider: driverLabel })}
    data-testid="provider-auth-terminal-output"
  >
    {#if phase === "starting"}
      <span class="text-muted">{i18n.t("providers.terminal.starting", { command: i18n.ltr(loginCommandDisplay) })}</span>
    {:else if lines.length === 0}
      <span class="text-muted">{i18n.t("providers.terminal.waiting")}</span>
    {:else}
      {#each lines as line (line.id)}
        <div>{line.text || " "}</div>
      {/each}
    {/if}
  </div>

  {#if phase === "running"}
    <form class="flex items-center gap-1.5" onsubmit={(e) => void submitInput(e)}>
      <input
        type="text"
        class="field !h-7 flex-1 font-mono text-xs"
        dir="ltr"
        placeholder={i18n.t("providers.terminal.inputPlaceholder")}
        aria-label={i18n.t("providers.terminal.input")}
        autocomplete="off"
        spellcheck="false"
        bind:value={inputText}
        data-testid="provider-auth-terminal-input"
      />
      <button type="submit" class="btn btn-sm !h-7">{i18n.t("chat.send")}</button>
    </form>
  {:else if phase === "exited"}
    <p class="text-xs {exitCode === 0 ? 'text-ok' : 'text-warn'}" role="status">
      {exitCode === 0 ? i18n.t("providers.terminal.finished") : i18n.t("providers.terminal.exited", { code: exitCode === null ? i18n.t("common.unknown") : String(exitCode) })}
    </p>
  {/if}

  {#if error}
    <p class="text-xs text-danger" role="alert" data-testid="provider-auth-terminal-error">
      {error}
    </p>
  {/if}
</div>
