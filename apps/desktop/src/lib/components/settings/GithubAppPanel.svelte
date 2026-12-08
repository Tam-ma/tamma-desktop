<!--
  Settings → Tamma AI account → GitHub updates: the Tamma Desktop GitHub App on this computer.
  Connect opens GitHub's install page in the browser; the background service receives the
  result on this computer (or the person types the code GitHub shows). The panel shows which
  repositories send updates, when the last one arrived, and any problem, in plain words.
  Disconnect stops updates, unbinds the repositories and forgets the local state.

  Connect GitHub works only once Tamma AI is on, this computer is linked and the data notice is
  accepted. Until then the button is disabled with the reason from `tammaAi.account` (the same
  state the Tamma AI section shows), next to one button that does what is missing first.
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { untrack } from "svelte";
  import { ago, normalizeGithubStatus, updatesLabel, type GithubAppStatus } from "../../brain/github-app";
  import { tammaAi } from "../../brain/brain.svelte";
  import { githubFixKey } from "../../brain/account-state";
  import type { MessageKey } from "../../i18n/catalog.en";
  import { i18n } from "../../i18n/i18n.svelte";
  import TammaAiSentNotice from "../legal/TammaAiSentNotice.svelte";
  import { openExternal } from "../../shell/open-external";
  import { daemon } from "../../stores/daemon.svelte";
  import Icon from "../primitives/Icon.svelte";

  interface Props {
    /** Interval between status checks while connecting (tests shorten it). */
    pollMs?: number;
    /** Delay before looking again after "Check again" (tests shorten it). */
    recheckMs?: number;
  }
  let { pollMs = 1500, recheckMs = 2000 }: Props = $props();

  let status = $state<GithubAppStatus | null>(null);
  let loadError = $state<string | null>(null);
  let busy = $state(false);
  let code = $state("");
  let confirmingDisconnect = $state(false);
  let openedFor = "";
  let timer: ReturnType<typeof setTimeout> | null = null;

  const connect = $derived(status?.connect ?? null);
  const connecting = $derived(connect?.status === "waiting" || connect?.status === "confirming");
  const account = $derived(tammaAi.account);
  const blocker = $derived(account.githubBlocker);
  /** A connect attempt that ended before the account last changed; its message is out of date. */
  let staleConnectId = $state<string | null>(null);

  // Replies can arrive out of order (a poll that started before an action): an older one never
  // replaces a newer one that was already shown.
  let issued = 0;
  let shown = 0;

  async function call(op: Parameters<typeof daemon.call>[0]): Promise<void> {
    const seq = ++issued;
    try {
      const next = normalizeGithubStatus(await daemon.call(op));
      if (seq < shown) return;
      shown = seq;
      status = next;
      loadError = null;
    } catch {
      loadError = "Couldn't check GitHub updates. Make sure Tamma is running, then try again.";
    }
  }

  function schedule(): void {
    if (timer !== null) clearTimeout(timer);
    timer = null;
    if (!connecting) return;
    timer = setTimeout(() => {
      timer = null;
      void call({ op: "brain_github_status" }).then(schedule);
    }, pollMs);
  }

  async function act(op: Parameters<typeof daemon.call>[0]): Promise<void> {
    busy = true;
    try {
      await call(op);
    } finally {
      busy = false;
    }
    schedule();
  }

  async function openInstall(): Promise<void> {
    const url = connect?.installUrl;
    if (!url || blocker !== null) return;
    try {
      await openExternal(url);
    } catch {
      loadError = "Couldn't open your browser. Click Open GitHub again.";
    }
  }

  async function startConnect(): Promise<void> {
    await act({ op: "brain_github_connect_start" });
    // Open GitHub once per attempt; "Open GitHub again" is there if the tab was closed.
    if (connect?.status === "waiting" && connect.installUrl && openedFor !== connect.id) {
      openedFor = connect.id;
      await openInstall();
    }
  }

  async function submitCode(e: SubmitEvent): Promise<void> {
    e.preventDefault();
    const value = code.trim();
    if (!value || blocker !== null) return;
    await act({ op: "brain_github_connect_code", code: value });
    if (status?.connected) code = "";
  }

  /** "Check again": the bindings are re-checked in the background, so look again shortly. */
  async function checkAgain(): Promise<void> {
    await act({ op: "brain_github_sync" });
    for (const delay of [recheckMs, recheckMs * 2]) {
      await new Promise((r) => setTimeout(r, delay));
      await call({ op: "brain_github_status" });
    }
  }

  /** Turns Tamma AI on, accepts the notice shown here and links this computer, then connects. */
  async function fixAndConnect(): Promise<void> {
    await tammaAi.link(!account.notice);
    if (tammaAi.account.githubBlocker === null) await startConnect();
  }

  async function disconnect(): Promise<void> {
    confirmingDisconnect = false;
    await act({ op: "brain_github_disconnect" });
  }

  $effect(() => {
    untrack(() => {
      void call({ op: "brain_github_status" }).then(schedule);
      if (!tammaAi.status) void tammaAi.refresh();
    });
    return () => {
      if (timer !== null) clearTimeout(timer);
    };
  });

  // Signing in or out of Tamma AI, linking, or turning it off resets GitHub updates: look again,
  // and stop showing the message of an attempt made before the change.
  let seenAccount: string | undefined;
  $effect(() => {
    const key = `${account.phase}:${account.tammaAiOn}:${account.notice}:${tammaAi.status?.email ?? ""}`;
    untrack(() => {
      if (seenAccount !== undefined && key !== seenAccount) {
        staleConnectId = status?.connect?.id ?? null;
        void call({ op: "brain_github_status" });
      }
      seenAccount = key;
    });
  });
</script>

<section class="card flex flex-col gap-3 p-4 text-xs" aria-labelledby="github-updates-title" data-testid="github-app-panel">
  <div class="flex items-start justify-between gap-3">
    <div class="flex items-start gap-2.5">
      <Icon name="link" size={16} class="mt-0.5 text-muted" />
      <div>
        <h3 id="github-updates-title" class="text-[13px] font-semibold text-fg">GitHub updates</h3>
        <p class="mt-0.5 leading-relaxed text-muted">
          Hear about new issues, comments, pull requests and checks in your projects' GitHub repositories as they happen, instead of waiting for the next check.
          Tamma AI only receives numbers that say what changed. Tamma reads the details from GitHub with your own GitHub sign-in.
        </p>
      </div>
    </div>
    {#if status?.connected}
      <span class="chip !h-5 shrink-0 text-2xs text-ok" data-testid="github-app-connected">Connected</span>
    {:else if status}
      <span class="chip !h-5 shrink-0 text-2xs text-muted" data-testid="github-app-not-connected">Not connected</span>
    {/if}
  </div>

  {#if loadError}
    <p class="text-warn" role="alert" data-testid="github-app-error">{loadError}</p>
  {/if}

  {#if !status && !loadError}
    <p class="text-muted" role="status">Checking GitHub updates…</p>
  {:else if status}
    {#if status.problem}
      <p class="rounded-md bg-surface-2 px-3 py-2 text-warn" role="status" data-testid="github-app-problem">{status.problem}</p>
    {/if}

    {#if connecting && connect}
      <div class="flex flex-col gap-2 rounded-md border border-line p-3" data-testid="github-app-connecting" aria-live="polite">
        {#if blocker !== null}
          <!-- The account changed under a waiting attempt: say why it can't finish; only Cancel. -->
          <p class="text-warn" role="status" data-testid="github-app-blocked" data-blocker={blocker}>{i18n.t(`tammaAi.github.blocked.${blocker}` as MessageKey)}</p>
        {:else}
        {#if connect.message && connect.status === "waiting"}
          <p class="text-warn" role="status" data-testid="github-app-connect-note">{connect.message}</p>
        {/if}
        {#if connect.status === "confirming"}
          <p class="font-medium">Finishing up…</p>
        {:else if connect.needsCode}
          <p class="font-medium">Install Tamma Desktop on GitHub in your browser.</p>
          <p class="text-muted">When GitHub shows a code, type it here.</p>
          <form class="flex flex-wrap items-center gap-2" onsubmit={submitCode} data-testid="github-app-code-form">
            <label class="sr-only" for="github-app-code">Code from GitHub</label>
            <input {...plainText}
              id="github-app-code"
              class="field w-40 font-mono uppercase"
              placeholder="ABCDE-12345"
              autocomplete="off"
              maxlength="16"
              bind:value={code}
              data-testid="github-app-code"
            />
            <button data-testid="github-app-code-submit" type="submit" class="btn btn-sm btn-primary" disabled={busy || !code.trim()}>Confirm</button>
          </form>
          <p class="text-muted">Never give this code to anyone. It connects GitHub to your Tamma account.</p>
        {:else}
          <p class="font-medium">Install Tamma Desktop on GitHub in your browser.</p>
          <p class="text-muted">Choose the repositories Tamma should hear about. Tamma finishes on its own when GitHub sends you back.</p>
        {/if}
        {/if}
        <div class="flex flex-wrap gap-2">
          {#if connect.installUrl && blocker === null}
            <button type="button" class="btn btn-sm" onclick={openInstall} data-testid="github-app-open"><Icon name="external" size={13} />Open GitHub again</button>
          {/if}
          <button type="button" class="btn btn-sm" disabled={busy} onclick={() => act({ op: "brain_github_connect_cancel" })} data-testid="github-app-cancel"><Icon name="x" size={13} />Cancel</button>
        </div>
      </div>
    {:else if connect && connect.message && !status.connected && blocker === null && connect.id !== staleConnectId}
      <p class="text-warn" role="status" data-testid="github-app-connect-result" data-status={connect.status}>{connect.message}</p>
    {/if}

    {#if status.connected}
      <dl class="divide-y divide-line rounded-lg border border-line bg-surface-2 px-3">
        <div class="flex items-center justify-between gap-3 py-2">
          <dt class="text-muted">Updates</dt>
          <dd data-testid="github-app-updates" data-updates={status.updates}>{updatesLabel(status.updates)}</dd>
        </div>
        <div class="flex items-center justify-between gap-3 py-2">
          <dt class="text-muted">Last update</dt>
          <dd data-testid="github-app-last-event">{status.lastEventAtMs ? ago(status.lastEventAtMs) : "None yet"}</dd>
        </div>
        <div class="flex items-center justify-between gap-3 py-2">
          <dt class="text-muted">GitHub installation</dt>
          <dd class="font-mono text-2xs" data-testid="github-app-installation">{status.installationId}</dd>
        </div>
      </dl>

      <div class="flex flex-col gap-1.5">
        <h4 class="font-semibold">Repositories</h4>
        {#if status.repos.length === 0}
          <p class="text-muted" data-testid="github-app-no-repos">None of your projects use a GitHub repository yet. Add a project whose origin is on GitHub and it shows up here.</p>
        {:else}
          <ul class="flex flex-col gap-1.5" data-testid="github-app-repos">
            {#each status.repos as r (r.projectId)}
              <li class="flex flex-col gap-0.5 rounded-md border border-line px-3 py-2" data-testid="github-app-repo" data-bound={r.bound}>
                <div class="flex items-center justify-between gap-3">
                  <span class="truncate font-mono" dir="ltr">{r.repo}</span>
                  {#if r.bound}
                    <span class="shrink-0 text-ok">Receiving updates</span>
                  {:else}
                    <span class="shrink-0 text-warn">Not receiving updates</span>
                  {/if}
                </div>
                <span class="truncate text-muted">{r.projectName}</span>
                {#if r.problem}
                  <span class="text-warn" data-testid="github-app-repo-problem">{r.problem}</span>
                {/if}
              </li>
            {/each}
          </ul>
        {/if}
      </div>

      {#if confirmingDisconnect}
        <div class="flex flex-col gap-2 rounded-md border border-line p-3" role="alertdialog" aria-labelledby="github-disconnect-title" data-testid="github-app-disconnect-confirm">
          <p id="github-disconnect-title" class="font-medium">Stop GitHub updates on this computer?</p>
          <p class="text-muted">
            Tamma stops listening and forgets which repositories it connected. Your issues and settings stay as they are.
            To remove the app from GitHub completely, uninstall Tamma Desktop in your GitHub settings.
          </p>
          <div class="flex flex-wrap gap-2">
            <button type="button" class="btn btn-sm btn-danger" disabled={busy} onclick={disconnect} data-testid="github-app-disconnect-yes">Disconnect</button>
            <button data-testid="github-app-disconnect-cancel" type="button" class="btn btn-sm" onclick={() => (confirmingDisconnect = false)}>Keep updates</button>
          </div>
        </div>
      {:else}
        <div class="flex flex-wrap gap-2">
          <button type="button" class="btn btn-sm" disabled={busy} onclick={checkAgain} data-testid="github-app-sync"><Icon name="refresh" size={13} />Check again</button>
          {#if !tammaAi.status?.borrowedSeat}
            <button type="button" class="btn btn-sm" disabled={busy} onclick={() => (confirmingDisconnect = true)} data-testid="github-app-disconnect"><Icon name="power" size={13} />Disconnect</button>
          {/if}
        </div>
      {/if}
    {:else if !connecting}
      {#if blocker}
        <p class="text-warn" role="status" data-testid="github-app-blocked" data-blocker={blocker}>{i18n.t(`tammaAi.github.blocked.${blocker}` as MessageKey)}</p>
        {#if account.linkError}
          <!-- The one-click fix failed: which step, in fixed words (never the server's). -->
          <p class="text-warn" role="alert" data-testid="github-app-fix-error" data-code={account.linkErrorCode}>{i18n.t(account.linkError, { code: account.linkErrorCode ?? "" })}</p>
        {/if}
        {#if account.githubFixable}
          {#if !account.notice}
            <div data-testid="github-app-notice"><TammaAiSentNotice place="github" /></div>
          {/if}
          <button type="button" class="btn btn-sm btn-primary self-start" disabled={busy || tammaAi.busy} onclick={fixAndConnect} data-testid="github-app-fix"><Icon name="key" size={13} />{i18n.t(githubFixKey(account))}</button>
        {/if}
      {/if}
      <button type="button" class="btn btn-sm self-start {blocker ? '' : 'btn-primary'}" disabled={busy || blocker !== null} aria-disabled={blocker !== null} onclick={startConnect} data-testid="github-app-connect"><Icon name="external" size={13} />Connect GitHub</button>
    {/if}
  {/if}
</section>
