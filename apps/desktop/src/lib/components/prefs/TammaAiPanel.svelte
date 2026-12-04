<!--
  Tamma AI (Wave 14C): the Free / Tamma AI mode switch, Brain connection, device identity and
  revocation, with inline guidance for ENTITLEMENT.TAMMA_AI_REQUIRED and
  WORKFLOW.VERSION_RETIRED.

  Every line about the account (connection, "This computer", the link button) reads one derived
  state, `tammaAi.account`, so the page can't say "Signed in" and "not connected" at once.

  Wave 16B account: one-click browser sign-in. "Sign in" asks tammad to start the device flow;
  the panel shows the verification link (https / loopback only) and the user code, polls until
  approved, then shows the plan, Upgrade / Manage plan and Sign out. No credential is ever
  entered or received here — the seat and refresh values stay inside tammad.
-->
<script lang="ts">
  import { copyText } from "../../shell/handoff";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import { tammaAi } from "../../brain/brain.svelte";
  import { linkButtonKey, safeCode } from "../../brain/account-state";
  import { accountUrl, denialMessageKey, isReconnectingReason, isTerminalRunStatus, runStatusKey, shortThumb } from "../../brain/tamma-ai";
  import { i18n } from "../../i18n/i18n.svelte";
  import { isCompletionAllDone } from "../../workflows/completion";
  import BrainWaitCard from "../canvas/BrainWaitCard.svelte";
  import RunCompletionCard from "../canvas/RunCompletionCard.svelte";
  import LegalLinks from "../legal/LegalLinks.svelte";
  import TammaAiSentNotice from "../legal/TammaAiSentNotice.svelte";
  import Icon from "../primitives/Icon.svelte";

  $effect(() => {
    void tammaAi.refresh();
  });

  const st = $derived(tammaAi.status);
  // Countdown clock for the wait cards.
  let now = $state(Date.now());
  $effect(() => {
    if (tammaAi.waits.length === 0) return;
    const t = setInterval(() => (now = Date.now()), 1000);
    return () => clearInterval(t);
  });
  const paid = $derived(st?.enabled ?? false);
  // Another computer's sign-in: tammad refuses sign in, sign out and unlink, so they're hidden.
  const borrowed = $derived(st?.borrowedSeat ?? false);
  // One account story for the whole page (see account-state.ts).
  const account = $derived(tammaAi.account);
  const login = $derived(tammaAi.login);
  const verifyLink = $derived(login?.verificationUriComplete ?? login?.verificationUri ?? null);
  const verificationPage = $derived(login?.verificationUri);
  const manageLink = $derived(st ? accountUrl(st.authUrl) : null);

  async function copyVerificationPage(): Promise<void> {
    if (!verificationPage) return;
    const copied = await copyText(verificationPage);
    ui.notice = copied
      ? { level: "info", message: i18n.t("approval.copied") }
      : { level: "error", message: i18n.t("lineage.exportFailed") };
  }

</script>

{#snippet linkError()}
  {#if account.linkError}
    <p class="text-xs text-warn" role="alert" data-testid="tamma-ai-link-error" data-code={account.linkErrorCode}>
      {i18n.t("tammaAi.link.failedTitle")} {i18n.t(account.linkError, { code: account.linkErrorCode ?? "" })}
    </p>
  {/if}
{/snippet}

<section class="card flex flex-col gap-3 p-4" aria-labelledby="prefs-tamma-ai" data-testid="tamma-ai-panel">
  <h2 id="prefs-tamma-ai" class="flex items-center gap-2 text-sm font-semibold"><Icon name="sparkles" size={15} class="text-faint" />{i18n.t("tammaAi.title")}</h2>
  <p class="text-xs text-muted">{i18n.t("tammaAi.body")}</p>

  {#if st}
    <div class="seg self-start" role="radiogroup" aria-label={i18n.t("tammaAi.mode")}>
      <button type="button" role="radio" aria-checked={!paid} disabled={tammaAi.busy} onclick={() => tammaAi.setEnabled(false)} data-testid="tamma-ai-free">{i18n.t("tammaAi.free")}</button>
      <button type="button" role="radio" aria-checked={paid} disabled={tammaAi.busy} onclick={() => tammaAi.setEnabled(true)} data-testid="tamma-ai-paid">{i18n.t("tammaAi.paid")}</button>
    </div>
    <p class="text-xs {paid ? 'text-accent' : 'text-muted'}" data-testid="tamma-ai-mode" data-mode={st.mode} aria-live="polite">
      {paid ? i18n.t("tammaAi.paidBody") : i18n.t("tammaAi.freeBody")}
    </p>

    <dl class="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1.5 text-xs">
      <dt class="text-muted">{i18n.t("tammaAi.connection")}</dt>
      <dd data-testid="tamma-ai-connection" data-phase={account.phase}>
        {#if account.phase === "expired"}<span class="text-warn">{i18n.t("tammaAi.conn.expired")}</span>
        {:else if account.phase === "signedOut"}{paid ? i18n.t("tammaAi.conn.signedOut") : i18n.t("tammaAi.conn.off")}
        {:else if account.phase === "notLinked"}{i18n.t("tammaAi.conn.unregistered")}
        {:else if account.phase === "linkFailed"}<span class="text-warn">{i18n.t("tammaAi.conn.linkFailed")}</span>
        {:else if account.phase === "linkedLocal"}{i18n.t("tammaAi.conn.linkedLocal")}
        {:else}<span class="text-ok">{i18n.t("tammaAi.conn.ready")}</span>{/if}
      </dd>
      <dt class="text-muted">{i18n.t("tammaAi.registered")}</dt>
      <dd data-testid="tamma-ai-registered" data-linked={account.linked}>{account.linked ? i18n.t("tammaAi.linked") : i18n.t("tammaAi.notLinked")}</dd>
    </dl>
    {#if paid}
      <!-- The engine a paid seat's new runs use; a free seat always uses Lite. -->
      {@const choosable = account.signedIn && st.engineChoosable}
      <div class="flex flex-col gap-1.5" data-testid="tamma-ai-engine" data-engine={st.engine} data-choice={st.engineChoice}>
        <span id="prefs-tamma-ai-engine" class="text-xs text-muted">{i18n.t("tammaAi.engine")}</span>
        <div class="seg self-start" role="radiogroup" aria-labelledby="prefs-tamma-ai-engine">
          {#each ["full", "lite"] as const as engine (engine)}
            <button
              type="button"
              role="radio"
              aria-checked={choosable ? st.engineChoice === engine : st.engine === engine}
              disabled={!choosable || tammaAi.busy}
              onclick={() => tammaAi.setEngine(engine)}
              data-testid={`tamma-ai-engine-${engine}`}>{i18n.t(`tammaAi.engine.${engine}`)}</button
            >
          {/each}
        </div>
        <p class="text-xs text-muted" data-testid="tamma-ai-engine-note">
          {#if choosable}{i18n.t("tammaAi.engine.body")}{:else if account.signedIn}{i18n.t("tammaAi.engine.freeOnly")}{:else}{i18n.t("tammaAi.engine.signedOut")}{/if}
        </p>
      </div>
    {/if}
    <!-- Technical identifiers: useful for support and self-hosting, out of the way otherwise. -->
    <details class="text-xs" data-testid="tamma-ai-advanced">
      <summary class="cursor-pointer select-none text-muted" aria-label={i18n.t("tammaAi.advanced")} data-testid="tamma-ai-advanced-toggle">{i18n.t("tammaAi.advanced")}</summary>
      <dl class="mt-2 grid grid-cols-[auto_1fr] gap-x-4 gap-y-1.5">
        <dt class="text-muted">{i18n.t("tammaAi.url")}</dt>
        <dd class="truncate font-mono" dir="ltr" title={st.brainUrl}>{st.brainUrl}</dd>
        <dt class="text-muted">{i18n.t("tammaAi.device")}</dt>
        <dd class="truncate font-mono" dir="ltr" data-testid="tamma-ai-device">{st.deviceId}</dd>
        <dt class="text-muted">{i18n.t("tammaAi.thumbprint")}</dt>
        <dd class="font-mono" dir="ltr" title={st.thumbprint}>{shortThumb(st.thumbprint)}</dd>
      </dl>
    </details>

    <div class="flex flex-col gap-2 rounded-md border border-line p-3" data-testid="tamma-ai-account" aria-labelledby="prefs-tamma-ai-account">
      <h3 id="prefs-tamma-ai-account" class="text-xs font-semibold">{i18n.t("tammaAi.account")}</h3>
      {#if borrowed}
        <p class="text-xs text-muted" role="status" data-testid="tamma-ai-borrowed">{i18n.t("tammaAi.borrowed")}</p>
      {/if}
      <!-- A sign-in in progress comes first: it may be replacing an expired one. -->
      {#if login?.status === "pending"}
        {#if isReconnectingReason(login.reason)}
          <p class="text-xs text-warn" role="status" data-testid="tamma-ai-sign-in-note">{i18n.t("tammaAi.signIn.reconnecting")}</p>
        {/if}
        <p class="text-xs font-medium" data-testid="tamma-ai-sign-in-pending">{i18n.t("tammaAi.signIn.pending")}</p>
        {#if verifyLink}
          <a class="btn btn-sm btn-primary self-start" href={verifyLink} target="_blank" rel="noopener noreferrer" data-testid="tamma-ai-verify-link"><Icon name="external" size={13} />{i18n.t("tammaAi.signIn.open")}</a>
        {/if}
        {#if login.userCode}
          {#if verificationPage}
            <div class="flex flex-wrap items-center gap-2">
              <p class="min-w-0 select-text break-words text-xs text-muted">{i18n.t("tammaAi.signIn.fallback", { page: verificationPage })}</p>
              <button type="button" class="btn btn-sm" onclick={copyVerificationPage} data-testid="tamma-ai-copy-address">{i18n.t("tammaAi.signIn.copyAddress")}</button>
            </div>
          {:else}
            <p class="text-xs text-muted">{i18n.t("tammaAi.signIn.code")}</p>
          {/if}
          <output class="self-start rounded-md bg-surface-2 px-3 py-1.5 font-mono text-2xl font-semibold tracking-widest" dir="ltr" data-testid="tamma-ai-user-code">{login.userCode}</output>
        {/if}
        <p class="text-xs text-muted" aria-live="polite">{i18n.t("tammaAi.signIn.waiting")}</p>
        <button type="button" class="btn btn-sm self-start" onclick={() => tammaAi.cancelSignIn()} data-testid="tamma-ai-sign-in-cancel"><Icon name="x" size={13} />{i18n.t("tammaAi.signIn.cancel")}</button>
      {:else if account.signedIn}
        <p class="text-xs" data-testid="tamma-ai-signed-in" data-tier={st.seatTier}>{i18n.t("tammaAi.signedIn", { tier: i18n.t(`tammaAi.tier.${st.seatTier}`) })}</p>
        {#if account.engine}
          <p class="text-xs" data-testid="tamma-ai-engine-in-use" data-engine={account.engine}>{i18n.t("tammaAi.engine.inUse", { engine: i18n.t(`tammaAi.engine.name.${account.engine}`) })}</p>
        {/if}
        {#if !st.entitled}
          <p class="text-xs text-warn" data-testid="tamma-ai-not-entitled">{i18n.t("tammaAi.notEntitled")}</p>
        {/if}
        <div class="flex flex-wrap gap-2">
          {#if manageLink}
            <a class="btn btn-sm" href={manageLink} target="_blank" rel="noopener noreferrer" data-testid="tamma-ai-manage-plan"><Icon name="external" size={13} />{i18n.t("tammaAi.managePlan")}</a>
          {/if}
          {#if !borrowed}
            <button type="button" class="btn btn-sm" disabled={tammaAi.busy} onclick={() => tammaAi.signOut()} data-testid="tamma-ai-sign-out"><Icon name="power" size={13} />{i18n.t("tammaAi.signOut")}</button>
          {/if}
        </div>
      {:else if account.phase === "expired"}
        <!-- A stored seat that can't be used any more is not "Signed in". -->
        <p class="text-xs text-warn" role="status" data-testid="tamma-ai-expired">{i18n.t("tammaAi.expired")}</p>
        {#if !borrowed}
          <div class="flex flex-wrap gap-2">
            <button type="button" class="btn btn-sm btn-primary" disabled={tammaAi.busy} onclick={() => tammaAi.signIn()} data-testid="tamma-ai-sign-in"><Icon name="key" size={13} />{i18n.t("tammaAi.signInAgain")}</button>
            <button type="button" class="btn btn-sm" disabled={tammaAi.busy} onclick={() => tammaAi.signOut()} data-testid="tamma-ai-sign-out"><Icon name="power" size={13} />{i18n.t("tammaAi.signOut")}</button>
          </div>
        {/if}
      {:else if !borrowed}
        <p class="text-xs text-muted">{i18n.t("tammaAi.signIn.body")}</p>
        {#if login && login.status !== "completed"}
          <p class="text-xs text-warn" role="status" data-testid="tamma-ai-sign-in-result" data-status={login.status} data-reason={login.reason ?? undefined}>
            {login.status === "failed"
              ? i18n.t("tammaAi.signIn.failed", { code: login.detail ?? "BRAIN.LOCAL_STATE" })
              : login.status === "denied"
                ? i18n.t(denialMessageKey(login.reason))
                : i18n.t(`tammaAi.signIn.${login.status}`)}
          </p>
        {/if}
        <button type="button" class="btn btn-sm btn-primary self-start" disabled={tammaAi.busy} onclick={() => tammaAi.signIn()} data-testid="tamma-ai-sign-in"><Icon name="key" size={13} />{i18n.t("tammaAi.signIn")}</button>
        <p class="text-xs text-faint">{i18n.t("tammaAi.signIn.cliHint")} <code class="font-mono" dir="ltr">tamma ai login</code></p>
      {/if}
      <!-- Shown signed in or out: deleting an account must not depend on this computer's sign-in. -->
      <LegalLinks links={["your-data"]} place="account" />
    </div>

    {#if account.phase === "notLinked" || account.phase === "linkFailed"}
      <!-- Signed in but not linked: say why, show a failure's plain reason, offer to link. -->
      <div class="flex flex-col gap-2" data-testid="tamma-ai-link" data-phase={account.phase}>
        <p class="text-xs text-muted" data-testid="tamma-ai-link-why">{i18n.t(paid ? "tammaAi.link.why" : "tammaAi.link.whyOff")}</p>
        {@render linkError()}
        {#if !account.notice}
          <div class="text-xs" data-testid="tamma-ai-consent">
            <TammaAiSentNotice place="consent" />
          </div>
        {/if}
        <button type="button" class="btn btn-sm btn-primary self-start" disabled={tammaAi.busy || !account.entitled} onclick={() => tammaAi.link(!account.notice)} data-testid="tamma-ai-link-button"><Icon name="key" size={13} />{i18n.t(linkButtonKey(account))}</button>
      </div>
    {:else if account.linkError}
      <!-- Linked, but turning Tamma AI on (or accepting the notice) failed. -->
      {@render linkError()}
    {:else if account.phase === "ready" && !borrowed}
      <div class="flex flex-wrap gap-2">
        <button type="button" class="btn btn-sm" disabled={tammaAi.busy} onclick={() => tammaAi.revoke()} data-testid="tamma-ai-revoke"><Icon name="shield" size={13} />{i18n.t("tammaAi.revoke")}</button>
      </div>
    {/if}

    {#if account.signedIn && tammaAi.waits.length > 0}
      <div data-testid="tamma-ai-waits">
        {#each tammaAi.waits as wait (wait.runId + "/" + wait.waitId)}
          <BrainWaitCard {wait} {now} onRespond={(choice, answer) => tammaAi.respond(wait, choice, answer)} />
        {/each}
      </div>
    {/if}

    {#if account.signedIn && tammaAi.lastRun}
      {@const run = tammaAi.lastRun}
      {@const completion =
        daemon.state.completions[run.runId] ??
        daemon.state.completions[`brain-${run.runId}`] ??
        daemon.state.completions[run.workflowId] ??
        null}
      {@const runBlocked =
        run.status === "failed" ||
        run.status === "cancelled" ||
        run.status === "halted" ||
        run.status === "retired" ||
        run.status === "escalated" ||
        run.status === "running" ||
        run.status === "waiting" ||
        run.status === "waiting_for_limits" ||
        run.status === "rejected" ||
        run.status === "awaiting_children" ||
        run.status === "awaiting_human"}
      {@const allDone = !runBlocked && isCompletionAllDone(completion)}
      {@const completionNotFinished = !runBlocked && completion?.verdict === "not_finished"}
      {@const completionReadyToMerge = !runBlocked && completion?.verdict === "ready_to_merge"}
      <!-- The server saying "completed" is not done: until Tamma's own check is recorded it is
           shown as not checked yet, never as completed. -->
      {@const unchecked = !completion && (run.status === "completed" || run.status === "done")}
      {@const failedChecks = (completion?.checks ?? []).filter((c) => !c.ok).map((c) => c.id)}
      <div class="flex flex-col gap-2 rounded-md border border-border bg-surface-2 p-2.5 text-xs" aria-live="polite" data-testid="tamma-ai-run-status">
        <div class="flex flex-wrap items-center gap-2">
          <span class="font-semibold">{i18n.t("tammaAi.run.statusHeading")}</span>
          <span
            class="chip"
            data-testid="tamma-ai-run-state"
            data-status={allDone
              ? "done"
              : completionNotFinished
                ? "not_done"
                : completionReadyToMerge
                  ? "ready_to_merge"
                  : unchecked
                    ? "unchecked"
                    : run.status}
          >
            {allDone
              ? i18n.t("tammaAi.run.status.done")
              : completionNotFinished
                ? failedChecks.length > 0
                  ? i18n.t("tammaAi.run.status.notDoneChecks", { checks: failedChecks.join(", ") })
                  : i18n.t("tammaAi.run.status.not_done")
                : completionReadyToMerge
                  ? i18n.t("completion.readyToMerge")
                  : unchecked
                    ? i18n.t("tammaAi.run.status.unchecked")
                    : i18n.t(runStatusKey(run.status))}
          </span>
        </div>
        {#if completion && (!runBlocked || completion.verdict === "not_finished")}
          <RunCompletionCard {completion} compact />
        {/if}
        <dl class="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1">
          <dt class="text-muted">{i18n.t("tammaAi.run.runId")}</dt>
          <dd class="truncate font-mono" dir="ltr" data-testid="tamma-ai-run-id">{run.runId}</dd>
          <dt class="text-muted">{i18n.t("tammaAi.run.workflowId")}</dt>
          <dd class="truncate font-mono" dir="ltr">{run.workflowId}</dd>
          {#if run.stageId}
            <dt class="text-muted">{i18n.t("tammaAi.run.stage")}</dt>
            <dd class="font-mono" dir="ltr">{run.stageId}</dd>
          {/if}
          {#if run.children.length > 0}
            <dt class="text-muted">{i18n.t("tammaAi.run.children")}</dt>
            <dd class="font-mono tabular-nums">{run.children.length}</dd>
          {/if}
        </dl>
        <div class="flex flex-wrap gap-2">
          <button type="button" class="btn btn-sm" disabled={tammaAi.busy} onclick={() => tammaAi.refreshRun(run.runId)} data-testid="tamma-ai-run-refresh">
            {i18n.t("tammaAi.run.refresh")}
          </button>
          {#if !isTerminalRunStatus(run.status)}
            <button type="button" class="btn btn-sm" disabled={tammaAi.busy} onclick={() => tammaAi.cancelRun(run.runId)} data-testid="tamma-ai-run-cancel">
              {i18n.t("tammaAi.run.cancel")}
            </button>
          {/if}
        </div>
      </div>
    {/if}
  {:else}
    <p class="text-xs text-faint" data-testid="tamma-ai-unavailable">{i18n.t("tammaAi.unavailable")}</p>
  {/if}

  {#if tammaAi.failure}
    {@const g = tammaAi.failure.guidance}
    <div class="flex items-start gap-2 rounded-md border border-line bg-surface-2 p-2.5 text-xs" role="alert" data-testid="tamma-ai-guidance" data-code={tammaAi.failure.code}>
      <Icon name="info" size={14} class="mt-px shrink-0 text-warn" />
      <p>{g ? i18n.t(`tammaAi.guide.${g}`) : i18n.t("tammaAi.guide.generic", { code: safeCode(tammaAi.failure.code) ?? "BRAIN.LOCAL_STATE" })}</p>
    </div>
  {/if}
</section>
