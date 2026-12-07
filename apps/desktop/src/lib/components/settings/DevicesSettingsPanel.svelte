<!--
  Settings → Devices panel (Epic D7 mobile companion pairing & device management).

  Modeled on T3 Code's grouped settings layout (`SettingsSection` / `SettingsRow` /
  `ConnectDeviceApprovalSettings` / `AuthorizedClientsSettings`) using Quiet Studio
  2.0 tokens. Works 100% locally without a Tamma account, displays real empty states,
  and receives live updates via the single app-level event subscription (no polling).
-->
<script lang="ts">
  import { plainText } from "../../text-entry";
  import { untrack } from "svelte";
  import {
    formatCountdown,
    formatDeviceTimestamp,
    formatPlatform,
    formatSasChars,
    remainingMs,
    validateRelayUrl,
    type PairedDevice,
    type PairingInvitation,
    type PeerConnectChallenge,
    type PendingPairingRequest,
    type RemoteRouteKind,
  } from "../../devices/model";
  import { i18n } from "../../i18n/i18n.svelte";
  import { selectTransport } from "../../ipc/select";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";
  import Toggle from "../primitives/Toggle.svelte";
  import { connectionReason } from "../../welcome/start-error";
  import QrCodeSvg from "./devices/QrCodeSvg.svelte";
  import RevokeDeviceDialog from "./devices/RevokeDeviceDialog.svelte";

  // Settings splits this panel across two pages; without `page` everything shows, as before.
  let { page = undefined }: { page?: "devices" | "connection" } = $props();
  const showDevices = $derived(page === undefined || page === "devices");
  const showConnection = $derived(page === undefined || page === "connection");

  const DEFAULT_RELAY_URL_PLACEHOLDER = "https://tamma-relay.tamma.workers.dev";

  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let reconnecting = $state(false);

  // Access & transport settings (`remote.lan.enabled`, `remote.relay.enabled`, `remote.relay.url`).
  let savingSetting = $state<"lan" | "relay" | "relayUrl" | null>(null);
  let settingStatus = $state<string | null>(null);
  let settingError = $state<string | null>(null);
  let relayUrlDraft = $state(daemon.state.remoteSettings.relayUrl);
  let relayUrlDirty = $state(false);

  // Active QR pairing invitation (`device.pair.start`).
  let invitation = $state<PairingInvitation | null>(null);
  let startingPair = $state(false);
  let copiedUri = $state(false);
  let nowTick = $state(Date.now());

  // "Add another computer" pairing flow (`device.peer.connect` -> `device.peer.complete`).
  let addingComputer = $state(false);
  let peerUriDraft = $state("");
  let peerLabelDraft = $state("");
  let connectingPeer = $state(false);
  let completingPeer = $state(false);
  let peerChallenge = $state<PeerConnectChallenge | null>(null);
  let peerSasConfirmed = $state(false);
  let peerError = $state<string | null>(null);
  let peerStatus = $state<string | null>(null);

  // Pending approval & revocation mutations.
  let decidingRequestId = $state<string | null>(null);
  let decidingAction = $state<"approve" | "reject" | null>(null);
  let revokeTarget = $state<PairedDevice | null>(null);
  let revoking = $state(false);
  let revokeError = $state<string | null>(null);

  const daemonOffline = $derived(
    daemon.connection.source === "tammad" && daemon.state.live?.state === "disconnected",
  );
  const activeDevices = $derived(daemon.activeDevices);
  const revokedDevices = $derived(daemon.revokedDevices);
  const pendingPairings = $derived(daemon.state.pendingPairings);
  const activeRoute = $derived(daemon.state.remoteStatus?.activeRoute ?? null);
  const invitationExpired = $derived(
    invitation !== null && remainingMs(invitation.expiresAt, nowTick) <= 0,
  );
  const needsCountdownTick = $derived(
    (invitation !== null && !invitationExpired) ||
      pendingPairings.some((p) => p.expiresAt !== null && remainingMs(p.expiresAt, nowTick) > 0),
  );

  function routeLabel(kind: RemoteRouteKind): string {
    return i18n.t(`devices.transport.route.${kind}`);
  }

  // Keep local 1s countdown clock running ONLY while an invitation or pending request is unexpired.
  $effect(() => {
    if (!needsCountdownTick) return;
    nowTick = Date.now();
    const id = setInterval(() => {
      nowTick = Date.now();
    }, 1000);
    return () => clearInterval(id);
  });

  // Keep relay URL input in sync with resolved daemon config unless user is actively editing it.
  $effect(() => {
    const resolved = daemon.state.remoteSettings.relayUrl;
    if (!relayUrlDirty) {
      relayUrlDraft = resolved;
    }
  });

  async function refreshAll(): Promise<void> {
    if (daemonOffline || daemon.connection.phase !== "connected") return;
    loading = true;
    loadError = null;
    try {
      const results = await Promise.allSettled([
        daemon.loadRemoteSettings(),
        daemon.loadDevices(),
        daemon.loadPendingPairings(),
        daemon.loadRemoteStatus(),
      ]);
      const firstErr = results.find((r): r is PromiseRejectedResult => r.status === "rejected");
      if (firstErr && results.every((r) => r.status === "rejected")) {
        loadError = firstErr.reason instanceof Error ? firstErr.reason.message : String(firstErr.reason);
      }
    } finally {
      loading = false;
    }
  }

  // Load real daemon state once connected (or when reconnected).
  $effect(() => {
    const phase = daemon.connection.phase;
    const offline = daemonOffline;
    if (phase === "connected" && !offline) {
      untrack(() => {
        void refreshAll();
      });
    }
  });

  // React to `tamma://pair` deep links by starting the pairing flow automatically.
  $effect(() => {
    const launch = ui.pairingLaunch;
    const ready = daemon.connection.phase === "connected" && !daemonOffline;
    if (!launch || !ready) return;
    untrack(() => {
      ui.clearPairingLaunch();
      if (!invitation && !startingPair) {
        void startPairing();
      }
    });
  });

  async function updateToggle(kind: "lan" | "relay", enabled: boolean): Promise<void> {
    savingSetting = kind;
    settingError = null;
    settingStatus = null;
    try {
      const path = kind === "lan" ? "remote.lan.enabled" : "remote.relay.enabled";
      await daemon.setRemoteSetting(path, enabled);
      settingStatus = i18n.t("devices.transport.saved");
    } catch (e) {
      settingError = e instanceof Error ? e.message : String(e);
    } finally {
      savingSetting = null;
    }
  }

  async function saveRelayUrl(): Promise<void> {
    const check = validateRelayUrl(relayUrlDraft);
    if (!check.ok) {
      settingError = i18n.t("devices.transport.relayUrlInvalid");
      settingStatus = null;
      return;
    }
    savingSetting = "relayUrl";
    settingError = null;
    settingStatus = null;
    try {
      await daemon.setRemoteSetting("remote.relay.url", check.normalized);
      relayUrlDraft = check.normalized;
      relayUrlDirty = false;
      settingStatus = i18n.t("devices.transport.saved");
    } catch (e) {
      settingError = e instanceof Error ? e.message : String(e);
    } finally {
      savingSetting = null;
    }
  }

  async function startPairing(): Promise<void> {
    startingPair = true;
    loadError = null;
    copiedUri = false;
    try {
      const inv = await daemon.startDevicePairing();
      nowTick = Date.now();
      invitation = inv;
    } catch (e) {
      loadError = e instanceof Error ? e.message : String(e);
    } finally {
      startingPair = false;
    }
  }

  function closePairing(): void {
    invitation = null;
    copiedUri = false;
  }

  function openAddComputer(): void {
    addingComputer = true;
    peerSasConfirmed = false;
    peerError = null;
    peerStatus = null;
  }

  function closeAddComputer(): void {
    addingComputer = false;
    peerChallenge = null;
    peerSasConfirmed = false;
    peerUriDraft = "";
    peerLabelDraft = "";
    peerError = null;
  }

  async function startComputerConnect(): Promise<void> {
    const uri = peerUriDraft.trim();
    if (!uri) return;
    connectingPeer = true;
    peerSasConfirmed = false;
    peerError = null;
    peerStatus = null;
    try {
      const challenge = await daemon.connectComputerPeer(uri);
      nowTick = Date.now();
      peerChallenge = challenge;
    } catch (e) {
      peerError = e instanceof Error ? e.message : String(e);
    } finally {
      connectingPeer = false;
    }
  }

  async function finishComputerConnect(): Promise<void> {
    if (!peerChallenge || !peerSasConfirmed) return;
    completingPeer = true;
    peerError = null;
    try {
      await daemon.completeComputerPeer(peerChallenge.pairingId, peerChallenge.sas, peerLabelDraft);
      peerStatus = i18n.t("devices.computer.connected");
      addingComputer = false;
      peerChallenge = null;
      peerSasConfirmed = false;
      peerUriDraft = "";
      peerLabelDraft = "";
    } catch (e) {
      peerError = e instanceof Error ? e.message : String(e);
    } finally {
      completingPeer = false;
    }
  }

  async function copyPairingUri(): Promise<void> {
    if (!invitation) return;
    try {
      await navigator.clipboard.writeText(invitation.uri);
      copiedUri = true;
    } catch {
      copiedUri = false;
    }
  }

  async function approveRequest(req: PendingPairingRequest): Promise<void> {
    decidingRequestId = req.requestId;
    decidingAction = "approve";
    loadError = null;
    try {
      await daemon.approveDevicePairing(req.requestId, req.sas ?? undefined);
      invitation = null;
    } catch (e) {
      loadError = e instanceof Error ? e.message : String(e);
    } finally {
      decidingRequestId = null;
      decidingAction = null;
    }
  }

  async function rejectRequest(req: PendingPairingRequest): Promise<void> {
    decidingRequestId = req.requestId;
    decidingAction = "reject";
    loadError = null;
    try {
      await daemon.rejectDevicePairing(req.requestId);
    } catch (e) {
      loadError = e instanceof Error ? e.message : String(e);
    } finally {
      decidingRequestId = null;
      decidingAction = null;
    }
  }

  function requestRevoke(device: PairedDevice): void {
    revokeError = null;
    revokeTarget = device;
  }

  async function confirmRevoke(device: PairedDevice): Promise<void> {
    revoking = true;
    revokeError = null;
    try {
      await daemon.revokeDevice(device.deviceId);
      revokeTarget = null;
    } catch (e) {
      revokeError = e instanceof Error ? e.message : String(e);
    } finally {
      revoking = false;
    }
  }

  async function reconnectDaemon(): Promise<void> {
    reconnecting = true;
    try {
      await daemon.reconnect(selectTransport());
      await refreshAll();
    } finally {
      reconnecting = false;
    }
  }
</script>

<div class="mx-auto flex max-w-3xl flex-col gap-6 {page === undefined ? 'p-5' : 'px-6 pb-6'}" data-testid="devices-settings" data-page={page}>
  <!-- Header -->
  <div class="flex flex-wrap items-start justify-between gap-3">
    <div class="min-w-0 flex-1">
      <h2 class="text-base font-semibold text-fg">{i18n.t("devices.title")}</h2>
      <p class="mt-0.5 max-w-2xl text-xs text-muted">{i18n.t("devices.subtitle")}</p>
    </div>

    <div class="flex flex-wrap items-center gap-2">
      <button
        type="button"
        class="btn btn-sm"
        disabled={loading || daemonOffline}
        data-testid="devices-refresh-btn"
        onclick={() => void refreshAll()}
      >
        <Icon name="refresh" size={13} />{loading ? i18n.t("devices.refreshing") : i18n.t("devices.refresh")}
      </button>
      <button
        type="button"
        class="btn btn-sm"
        disabled={daemonOffline || connectingPeer || completingPeer}
        data-testid="add-computer-btn"
        onclick={openAddComputer}
      >
        <Icon name="server" size={13} />{i18n.t("devices.addComputer")}
      </button>
      <button
        type="button"
        class="btn btn-sm btn-primary"
        disabled={daemonOffline || startingPair}
        data-testid="pair-phone-btn"
        onclick={() => void startPairing()}
      >
        <Icon name="smartphone" size={13} />{startingPair ? i18n.t("devices.startingPair") : i18n.t("devices.pairPhone")}
      </button>
    </div>
  </div>

  {#if daemonOffline}
    <div
      class="card flex flex-wrap items-center gap-3 border-warn/40 bg-warn/10 p-4 text-xs"
      role="alert"
      data-testid="devices-daemon-offline"
    >
      <Icon name="alert" size={16} class="shrink-0 text-warn" />
      <div class="min-w-0 flex-1">
        <p class="font-semibold text-fg">{i18n.t("devices.daemonOfflineTitle")}</p>
        <p class="text-muted">
          {connectionReason(daemon.state.live?.code, daemon.state.live?.reason) || i18n.t("devices.daemonOfflineBody")}
        </p>
      </div>
      <button data-testid="devices-reconnect"
        type="button"
        class="btn btn-sm btn-primary"
        disabled={reconnecting}
        onclick={() => void reconnectDaemon()}
      >
        <Icon name="refresh" size={13} />{reconnecting ? i18n.t("devices.reconnecting") : i18n.t("devices.reconnect")}
      </button>
    </div>
  {/if}

  {#if loadError}
    <div
      class="flex items-center gap-2 rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-xs text-danger"
      role="alert"
      data-testid="devices-error"
    >
      <Icon name="alert" size={14} class="shrink-0" />
      <span class="flex-1">{loadError}</span>
      <button data-testid="devices-dismiss-error"
        type="button"
        class="icon-btn !size-6"
        aria-label={i18n.t("devices.dismissError")}
        onclick={() => (loadError = null)}
      >
        <Icon name="x" size={12} />
      </button>
    </div>
  {/if}

  <!-- Pending pairing approval queue (SAS verification) -->
  {#if showDevices && pendingPairings.length > 0}
    <section class="space-y-2.5" aria-labelledby="devices-pending-heading" data-testid="pending-pairings-section">
      <div class="flex items-center justify-between px-1">
        <h3 id="devices-pending-heading" class="flex items-center gap-2 text-sm font-semibold text-fg">
          <Icon name="shield" size={14} class="text-faint" />
          {i18n.t("devices.pending.heading")}
        </h3>
      </div>

      <div class="card divide-y divide-line overflow-hidden">
        {#each pendingPairings as req (req.requestId)}
          {@const busy = decidingRequestId === req.requestId}
          {@const sasChars = req.sas ? formatSasChars(req.sas) : []}
          <div class="flex flex-col gap-4 p-4" data-testid="pending-pairing-row" data-request-id={req.requestId}>
            <div class="flex flex-wrap items-start justify-between gap-3">
              <div class="min-w-0 flex-1 space-y-1">
                <div class="flex flex-wrap items-center gap-2">
                  <span class="text-sm font-semibold text-fg">{req.label}</span>
                  {#if req.deviceKind === "desktop"}
                    <span class="chip bg-surface-2 text-fg">{i18n.t("devices.list.kindComputer")}</span>
                  {/if}
                  <span class="chip bg-surface-2 text-muted">{formatPlatform(req.platform)}</span>
                  {#if req.jktPrefix}
                    <span class="font-mono text-2xs text-faint">
                      {i18n.t("devices.pending.keyPrefix", { prefix: req.jktPrefix })}
                    </span>
                  {/if}
                </div>
                <p class="text-xs text-muted">{i18n.t("devices.pending.sasHint")}</p>
              </div>
              {#if req.expiresAt !== null}
                <span class="chip bg-surface-2 font-mono tabular-nums text-muted" data-testid="pending-countdown">
                  <Icon name="clock" size={12} />
                  {i18n.t("devices.pair.expiresIn", { time: formatCountdown(req.expiresAt, nowTick) })}
                </span>
              {/if}
            </div>

            <!-- Big, unmistakable 4-character SAS verification code -->
            <div
              class="flex flex-col gap-3 rounded-xl border-2 border-sas-border bg-sas-surface p-4 sm:flex-row sm:items-center sm:justify-between"
              data-testid="sas-verification-box"
            >
              <div class="space-y-1.5">
                <p class="text-2xs font-semibold uppercase tracking-wider text-muted">
                  {i18n.t("devices.pending.codeLabel")}
                </p>
                {#if sasChars.length > 0}
                  <div
                    class="flex items-center gap-2"
                    aria-label="{i18n.t('devices.pending.codeLabel')}: {req.sas}"
                    data-testid="sas-code"
                  >
                    {#each sasChars as ch, idx (`${req.requestId}-${idx}`)}
                      <span
                        class="flex h-12 w-11 items-center justify-center rounded-lg border border-sas-border bg-bg font-mono text-3xl font-bold tabular-nums text-sas-fg"
                      >
                        {ch}
                      </span>
                    {/each}
                  </div>
                {:else}
                  <p class="text-xs text-muted" data-testid="sas-loading">{i18n.t("devices.pending.loadingSas")}</p>
                {/if}
              </div>

              <div class="flex items-center gap-2 self-end sm:self-center">
                <button
                  type="button"
                  class="btn btn-sm"
                  disabled={busy || daemonOffline}
                  data-testid="reject-pairing-btn"
                  onclick={() => void rejectRequest(req)}
                >
                  {busy && decidingAction === "reject" ? i18n.t("devices.pending.rejecting") : i18n.t("devices.pending.reject")}
                </button>
                <button
                  type="button"
                  class="btn btn-sm btn-primary"
                  disabled={busy || daemonOffline || !req.sas}
                  data-testid="approve-pairing-btn"
                  onclick={() => void approveRequest(req)}
                >
                  <Icon name="check" size={13} />
                  {busy && decidingAction === "approve" ? i18n.t("devices.pending.approving") : i18n.t("devices.pending.approve")}
                </button>
              </div>
            </div>
          </div>
        {/each}
      </div>
    </section>
  {/if}

  <!-- Add another computer flow (SAS-confirmed same-account desktop pairing) -->
  {#if showDevices && (addingComputer || peerStatus)}
    <section class="space-y-2.5" aria-labelledby="devices-computer-heading" data-testid="pair-computer-section">
      {#if addingComputer}
        <div class="flex items-center justify-between px-1">
          <h3 id="devices-computer-heading" class="text-sm font-semibold text-fg">
            {i18n.t("devices.computer.heading")}
          </h3>
          <button
            type="button"
            class="btn btn-sm btn-ghost"
            data-testid="close-add-computer-btn"
            onclick={closeAddComputer}
          >
            <Icon name="x" size={13} />{i18n.t("devices.computer.close")}
          </button>
        </div>

        <div class="card space-y-4 p-4">
          {#if !peerChallenge}
            <p class="text-xs leading-relaxed text-muted">{i18n.t("devices.computer.instructions")}</p>
            <div class="space-y-3">
              <div class="space-y-1">
                <label for="peer-pairing-uri" class="text-xs font-medium text-fg">
                  {i18n.t("devices.computer.uriLabel")}
                </label>
                <input {...plainText}
                  id="peer-pairing-uri"
                  type="text"
                  class="field w-full font-mono text-xs"
                  placeholder={i18n.t("devices.computer.uriPlaceholder")}
                  bind:value={peerUriDraft}
                  disabled={daemonOffline || connectingPeer}
                  data-testid="peer-uri-input"
                />
              </div>
              <div class="space-y-1">
                <label for="peer-computer-name" class="text-xs font-medium text-fg">
                  {i18n.t("devices.computer.nameLabel")}
                </label>
                <input {...plainText}
                  id="peer-computer-name"
                  type="text"
                  class="field w-full text-xs"
                  placeholder={i18n.t("devices.computer.namePlaceholder")}
                  bind:value={peerLabelDraft}
                  disabled={daemonOffline || connectingPeer}
                  data-testid="peer-label-input"
                />
              </div>
              <div class="flex items-center justify-end gap-2">
                <button
                  type="button"
                  class="btn btn-sm btn-primary"
                  disabled={daemonOffline || connectingPeer || !peerUriDraft.trim()}
                  data-testid="connect-peer-btn"
                  onclick={() => void startComputerConnect()}
                >
                  <Icon name="link" size={13} />
                  {connectingPeer ? i18n.t("devices.computer.connecting") : i18n.t("devices.computer.connect")}
                </button>
              </div>
            </div>
          {:else}
            {@const sasChars = formatSasChars(peerChallenge.sas)}
            <p class="text-xs leading-relaxed text-muted">{i18n.t("devices.computer.verifyHint")}</p>
            <div
              class="flex flex-col gap-3 rounded-xl border-2 border-sas-border bg-sas-surface p-4 sm:flex-row sm:items-center sm:justify-between"
              data-testid="peer-sas-box"
            >
              <div class="space-y-1.5">
                <p class="text-2xs font-semibold uppercase tracking-wider text-muted">
                  {i18n.t("devices.pending.codeLabel")}
                </p>
                <div
                  class="flex items-center gap-2"
                  aria-label="{i18n.t('devices.pending.codeLabel')}: {peerChallenge.sas}"
                  data-testid="peer-sas-code"
                >
                  {#each sasChars as ch, idx (`peer-${peerChallenge.pairingId}-${idx}`)}
                    <span
                      class="flex h-12 w-11 items-center justify-center rounded-lg border border-sas-border bg-bg font-mono text-3xl font-bold tabular-nums text-sas-fg"
                    >
                      {ch}
                    </span>
                  {/each}
                </div>
              </div>
              <button
                type="button"
                class="btn btn-sm btn-primary self-end sm:self-center"
                disabled={daemonOffline || completingPeer || !peerSasConfirmed}
                data-testid="complete-peer-btn"
                onclick={() => void finishComputerConnect()}
              >
                <Icon name="check" size={13} />
                {completingPeer ? i18n.t("devices.computer.finishing") : i18n.t("devices.computer.finish")}
              </button>
            </div>
            <label class="flex cursor-pointer items-center gap-2 text-xs text-fg">
              <input
                type="checkbox"
                bind:checked={peerSasConfirmed}
                disabled={daemonOffline || completingPeer}
                data-testid="peer-sas-confirm-checkbox"
              />
              <span>{i18n.t("devices.computer.confirmSas")}</span>
            </label>
          {/if}

          {#if peerError}
            <p class="text-xs text-danger" role="alert" data-testid="peer-connect-error">{peerError}</p>
          {/if}
        </div>
      {:else if peerStatus}
        <p class="px-1 text-xs text-ok" role="status" data-testid="peer-connect-status">{peerStatus}</p>
      {/if}
    </section>
  {/if}

  <!-- Active "Pair a phone" QR panel -->
  {#if showDevices && invitation}
    <section class="space-y-2.5" aria-labelledby="devices-pair-heading" data-testid="pairing-qr-section">
      <div class="flex items-center justify-between px-1">
        <h3 id="devices-pair-heading" class="text-sm font-semibold text-fg">{i18n.t("devices.pair.heading")}</h3>
        <button
          type="button"
          class="btn btn-sm btn-ghost"
          data-testid="close-pairing-btn"
          onclick={closePairing}
        >
          <Icon name="x" size={13} />{i18n.t("devices.pair.close")}
        </button>
      </div>

      <div class="card p-4">
        {#if invitationExpired}
          <div class="flex flex-col items-center gap-3 py-4 text-center" data-testid="pairing-expired">
            <span class="flex size-10 items-center justify-center rounded-xl bg-warn/15 text-warn">
              <Icon name="clock" size={20} />
            </span>
            <div class="space-y-1">
              <p class="text-sm font-semibold text-fg">{i18n.t("devices.pair.expired")}</p>
              <p class="text-xs text-muted">{i18n.t("devices.pair.expiredBody")}</p>
            </div>
            <button
              type="button"
              class="btn btn-sm btn-primary"
              disabled={startingPair || daemonOffline}
              data-testid="regenerate-qr-btn"
              onclick={() => void startPairing()}
            >
              <Icon name="refresh" size={13} />{i18n.t("devices.pair.regenerate")}
            </button>
          </div>
        {:else}
          <div class="flex flex-col gap-5 sm:flex-row sm:items-start">
            <div class="w-fit shrink-0 self-center rounded-xl border border-line bg-white p-3 sm:self-start">
              <QrCodeSvg value={invitation.uri} size={184} level="M" margin={2} label={i18n.t("devices.pair.qrAlt")} />
            </div>
            <div class="flex min-w-0 flex-1 flex-col gap-3">
              <p class="text-xs leading-relaxed text-muted">{i18n.t("devices.pair.instructions")}</p>

              <div class="flex flex-wrap items-center gap-2">
                <span
                  class="chip bg-surface-2 font-mono tabular-nums text-fg"
                  data-testid="pairing-countdown"
                >
                  <Icon name="clock" size={12} class="text-faint" />
                  {i18n.t("devices.pair.expiresIn", { time: formatCountdown(invitation.expiresAt, nowTick) })}
                </span>
                <span class="text-xs text-faint">{i18n.t("devices.pair.waitingScan")}</span>
              </div>

              <div class="flex flex-wrap items-center gap-2 pt-1">
                <button
                  type="button"
                  class="btn btn-sm"
                  data-testid="copy-pairing-uri-btn"
                  onclick={() => void copyPairingUri()}
                >
                  <Icon name={copiedUri ? "check" : "link"} size={13} />
                  {copiedUri ? i18n.t("devices.pair.copied") : i18n.t("devices.pair.copyUri")}
                </button>
                <button data-testid="devices-start-pairing-secondary"
                  type="button"
                  class="btn btn-sm btn-ghost"
                  disabled={startingPair || daemonOffline}
                  onclick={() => void startPairing()}
                >
                  <Icon name="refresh" size={13} />{i18n.t("devices.pair.regenerate")}
                </button>
              </div>
            </div>
          </div>
        {/if}
      </div>
    </section>
  {/if}

  <!-- Access & transport settings (grouped section, T3 Code style) -->
  {#if showConnection}
  <section class="space-y-2.5" aria-labelledby="devices-transport-heading" data-testid="devices-transport-section">
    <div class="flex flex-wrap items-center justify-between gap-2 px-1">
      <h3 id="devices-transport-heading" class="text-sm font-semibold text-fg">
        {i18n.t("devices.transport.heading")}
      </h3>
      {#if activeRoute}
        <span class="chip bg-surface-2 text-muted" data-testid="active-route-pill">
          <span class="inline-block size-1.5 rounded-full bg-ok"></span>
          {i18n.t("devices.transport.activeRoute", { route: routeLabel(activeRoute) })}
        </span>
      {/if}
    </div>

    <div class="card divide-y divide-line overflow-hidden">
      <div class="px-4 py-2.5">
        <Toggle
          testId="devices-lan-toggle"
          label={i18n.t("devices.transport.lanLabel")}
          hint={i18n.t("devices.transport.lanHint")}
          checked={daemon.state.remoteSettings.lanEnabled}
          disabled={daemonOffline || savingSetting !== null}
          onchange={(v) => void updateToggle("lan", v)}
        />
      </div>

      <div class="px-4 py-2.5">
        <Toggle
          testId="devices-relay-toggle"
          label={i18n.t("devices.transport.relayLabel")}
          hint={i18n.t("devices.transport.relayHint")}
          checked={daemon.state.remoteSettings.relayEnabled}
          disabled={daemonOffline || savingSetting !== null}
          onchange={(v) => void updateToggle("relay", v)}
        />

        {#if daemon.state.remoteSettings.relayEnabled}
          <div class="mt-2.5 flex flex-col gap-1.5 border-t border-line pt-3" data-testid="relay-url-row">
            <label for="remote-relay-url" class="text-xs font-medium text-fg">
              {i18n.t("devices.transport.relayUrlLabel")}
            </label>
            <div class="flex flex-wrap items-center gap-2">
              <input {...plainText}
                id="remote-relay-url"
                type="url"
                class="field min-w-0 flex-1 font-mono text-xs"
                placeholder={DEFAULT_RELAY_URL_PLACEHOLDER}
                value={relayUrlDraft}
                disabled={daemonOffline || savingSetting !== null}
                data-testid="relay-url-input"
                oninput={(e) => {
                  relayUrlDraft = e.currentTarget.value;
                  relayUrlDirty = true;
                  settingError = null;
                }}
              />
              <button
                type="button"
                class="btn btn-sm"
                disabled={daemonOffline || savingSetting !== null}
                data-testid="relay-url-save-btn"
                onclick={() => void saveRelayUrl()}
              >
                {savingSetting === "relayUrl" ? i18n.t("devices.transport.relayUrlSaving") : i18n.t("devices.transport.relayUrlSave")}
              </button>
            </div>
            <p class="text-2xs text-faint">{i18n.t("devices.transport.relayUrlHint")}</p>
          </div>
        {/if}
      </div>
    </div>

    {#if settingStatus}
      <p class="px-1 text-xs text-ok" role="status" data-testid="devices-transport-status">{settingStatus}</p>
    {/if}
    {#if settingError}
      <p class="px-1 text-xs text-danger" role="alert" data-testid="devices-transport-error">{settingError}</p>
    {/if}
  </section>
  {/if}

  <!-- Paired devices list -->
  {#if showDevices}
  <section class="space-y-2.5" aria-labelledby="devices-list-heading" data-testid="paired-devices-section">
    <div class="flex items-center justify-between px-1">
      <h3 id="devices-list-heading" class="text-sm font-semibold text-fg">
        {i18n.t("devices.list.heading")}
      </h3>
    </div>

    {#if activeDevices.length === 0}
      <div
        class="card flex flex-col items-center gap-3 border-dashed px-6 py-8 text-center"
        data-testid="devices-empty"
      >
        <span class="flex size-10 items-center justify-center rounded-xl bg-surface-2 text-accent">
          <Icon name="smartphone" size={20} />
        </span>
        <div class="max-w-md space-y-1">
          <h4 class="text-sm font-semibold text-fg">{i18n.t("devices.list.emptyTitle")}</h4>
          <p class="text-xs text-muted">{i18n.t("devices.list.emptyBody")}</p>
        </div>
        <button
          type="button"
          class="btn btn-sm btn-primary mt-1"
          disabled={daemonOffline || startingPair}
          data-testid="empty-pair-phone-btn"
          onclick={() => void startPairing()}
        >
          <Icon name="smartphone" size={13} />{i18n.t("devices.pairPhone")}
        </button>
      </div>
    {:else}
      <div class="card divide-y divide-line overflow-hidden" data-testid="paired-devices-list">
        {#each activeDevices as device (device.deviceId)}
          {@const isLive = device.activeSessions > 0}
          <div
            class="flex flex-col gap-3 px-4 py-3 sm:flex-row sm:items-center sm:justify-between"
            data-testid="paired-device-row"
            data-device-id={device.deviceId}
          >
            <div class="min-w-0 flex-1 space-y-1">
              <div class="flex flex-wrap items-center gap-2">
                <span
                  class="inline-block size-2 shrink-0 rounded-full {isLive ? 'bg-ok' : 'bg-faint'}"
                  aria-hidden="true"
                ></span>
                <span class="text-sm font-medium text-fg">{device.label}</span>
                {#if device.deviceKind === "desktop"}
                  <span class="chip bg-surface-2 text-fg" data-testid="device-kind-computer">
                    {i18n.t("devices.list.kindComputer")}
                  </span>
                {/if}
                <span class="chip bg-surface-2 text-muted">{formatPlatform(device.platform)}</span>
                {#if isLive}
                  <span class="chip border-ok/40 bg-ok/15 text-ok">
                    {i18n.t("devices.list.liveSessions", { count: device.activeSessions })}
                  </span>
                {/if}
                {#if device.repairRequired}
                  <span class="chip border-warn/40 bg-warn/15 text-warn">
                    {i18n.t("devices.list.repairRequired")}
                  </span>
                {/if}
              </div>
              <p class="text-xs text-muted">
                <span>{i18n.t("devices.list.pairedAt", { date: formatDeviceTimestamp(device.approvedAt, i18n.locale) })}</span>
                <span aria-hidden="true"> · </span>
                <span>
                  {device.lastSeenAt
                    ? i18n.t("devices.list.lastSeen", { date: formatDeviceTimestamp(device.lastSeenAt, i18n.locale) })
                    : i18n.t("devices.list.neverSeen")}
                </span>
              </p>
            </div>

            <div class="flex shrink-0 items-center justify-end gap-2">
              <button
                type="button"
                class="btn btn-sm text-danger hover:border-danger"
                disabled={daemonOffline}
                data-testid="revoke-device-btn"
                onclick={() => requestRevoke(device)}
              >
                {i18n.t("devices.list.revoke")}
              </button>
            </div>
          </div>
        {/each}
      </div>
    {/if}

    {#if revokedDevices.length > 0}
      <details class="card overflow-hidden" data-testid="revoked-devices-details">
        <summary class="cursor-pointer px-4 py-2.5 text-xs font-medium text-muted hover:text-fg" aria-label={i18n.t("devices.list.revokedHeading", { count: revokedDevices.length })} data-testid="revoked-devices-toggle">
          {i18n.t("devices.list.revokedHeading", { count: revokedDevices.length })}
        </summary>
        <div class="divide-y divide-line border-t border-line">
          {#each revokedDevices as device (device.deviceId)}
            <div class="flex flex-wrap items-center justify-between gap-2 px-4 py-2.5 text-xs text-muted">
              <div class="flex items-center gap-2">
                <span class="font-medium text-fg">{device.label}</span>
                <span class="chip bg-surface-2 text-muted">{formatPlatform(device.platform)}</span>
              </div>
              <span>
                {i18n.t("devices.list.revokedAt", { date: formatDeviceTimestamp(device.revokedAt, i18n.locale) })}
              </span>
            </div>
          {/each}
        </div>
      </details>
    {/if}
  </section>
  {/if}

  <RevokeDeviceDialog
    bind:device={revokeTarget}
    busy={revoking}
    error={revokeError}
    onConfirm={confirmRevoke}
  />
</div>
