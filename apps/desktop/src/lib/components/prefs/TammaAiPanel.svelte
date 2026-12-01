<!--
  Tamma AI (Wave 14C): the Free / Tamma AI mode switch, Brain connection, device identity and
  revocation, with inline guidance for ENTITLEMENT.TAMMA_AI_REQUIRED and
  WORKFLOW.VERSION_RETIRED.

  Wave 16B account: one-click browser sign-in. "Sign in" asks tammad to start the device flow;
  the panel shows the verification link (https / loopback only) and the user code, polls until
  approved, then shows the plan, Upgrade / Manage plan and Sign out. No credential is ever
  entered or received here — the seat and refresh values stay inside tammad.
-->
<script lang="ts">
  import { copyText } from "../../shell/handoff";
  import { ui } from "../../stores/ui.svelte";
  import { tammaAi } from "../../brain/brain.svelte";
  import {
    accountUrl,
    isTerminalRunStatus,
    MAX_RUN_SUMMARY_CHARS,
    MAX_RUN_TITLE_CHARS,
    parseLabels,
    runStatusKey,
    shortThumb,
    WORKFLOW_ID_RE,
  } from "../../brain/tamma-ai";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { MessageKey } from "../../i18n/catalog.en";
  import Icon from "../primitives/Icon.svelte";

  $effect(() => {
    void tammaAi.refresh();
  });

  const st = $derived(tammaAi.status);
  const paid = $derived(st?.enabled ?? false);
  const login = $derived(tammaAi.login);
  const verifyLink = $derived(login?.verificationUriComplete ?? login?.verificationUri ?? null);
  const verificationPage = $derived(login?.verificationUri);
  const manageLink = $derived(st ? accountUrl(st.authUrl) : null);

  let workflowId = $state("feature.v1");
  let title = $state("");
  let summary = $state("");
  let labelsInput = $state("");
  let confirmed = $state(false);
  let formError = $state<string | null>(null);

  const canSubmitRun = $derived(
    !tammaAi.busy && confirmed && title.trim().length > 0 && workflowId.trim().length > 0,
  );

  async function copyVerificationPage(): Promise<void> {
    if (!verificationPage) return;
    const copied = await copyText(verificationPage);
    ui.notice = copied
      ? { level: "info", message: i18n.t("approval.copied") }
      : { level: "error", message: i18n.t("lineage.exportFailed") };
  }

  async function submitRun(e: SubmitEvent): Promise<void> {
    e.preventDefault();
    formError = null;
    const wf = workflowId.trim();
    if (!WORKFLOW_ID_RE.test(wf)) {
      formError = i18n.t("tammaAi.run.errWorkflowId");
      return;
    }
    const cleanTitle = title.trim();
    if (!cleanTitle || [...cleanTitle].length > MAX_RUN_TITLE_CHARS) {
      formError = i18n.t("tammaAi.run.errTitle");
      return;
    }
    const cleanSummary = summary.trim();
    if ([...cleanSummary].length > MAX_RUN_SUMMARY_CHARS) {
      formError = i18n.t("tammaAi.run.errSummary");
      return;
    }
    const parsedLabels = parseLabels(labelsInput);
    if (!parsedLabels.ok) {
      formError = i18n.t(parsedLabels.reason === "tooMany" ? "tammaAi.run.errLabelsCount" : "tammaAi.run.errLabelLength");
      return;
    }
    if (!confirmed) {
      formError = i18n.t("tammaAi.run.errConfirm");
      return;
    }
    const run = await tammaAi.startRun(wf, cleanTitle, {
      ...(cleanSummary ? { summary: cleanSummary } : {}),
      ...(parsedLabels.labels.length > 0 ? { labels: parsedLabels.labels } : {}),
    });
    if (run) {
      title = "";
      summary = "";
      labelsInput = "";
      confirmed = false;
    }
  }
</script>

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
      <dd data-testid="tamma-ai-connection">
        {#if !paid}{i18n.t("tammaAi.conn.off")}{:else if !st.signedIn}{i18n.t("tammaAi.conn.signedOut")}{:else if !st.registered}{i18n.t("tammaAi.conn.unregistered")}{:else}<span class="text-ok">{i18n.t("tammaAi.conn.ready")}</span>{/if}
      </dd>
      <dt class="text-muted">{i18n.t("tammaAi.registered")}</dt>
      <dd data-testid="tamma-ai-registered">{st.registered ? i18n.t("tammaAi.yes") : i18n.t("tammaAi.no")}</dd>
    </dl>
    <!-- Technical identifiers: useful for support and self-hosting, out of the way otherwise. -->
    <details class="text-xs" data-testid="tamma-ai-advanced">
      <summary class="cursor-pointer select-none text-muted">{i18n.t("tammaAi.advanced")}</summary>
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
      {#if st.signedIn}
        <p class="text-xs" data-testid="tamma-ai-signed-in" data-tier={st.seatTier}>{i18n.t("tammaAi.signedIn", { tier: i18n.t(`tammaAi.tier.${st.seatTier}`) })}</p>
        {#if !st.entitled}
          <p class="text-xs text-warn" data-testid="tamma-ai-not-entitled">{i18n.t("tammaAi.notEntitled")}</p>
        {/if}
        <div class="flex flex-wrap gap-2">
          {#if manageLink}
            <a class="btn btn-sm" href={manageLink} target="_blank" rel="noopener noreferrer" data-testid="tamma-ai-manage-plan"><Icon name="external" size={13} />{i18n.t("tammaAi.managePlan")}</a>
          {/if}
          <button type="button" class="btn btn-sm" disabled={tammaAi.busy} onclick={() => tammaAi.signOut()} data-testid="tamma-ai-sign-out"><Icon name="power" size={13} />{i18n.t("tammaAi.signOut")}</button>
        </div>
      {:else if login?.status === "pending"}
        <p class="text-xs font-medium" data-testid="tamma-ai-sign-in-pending">{i18n.t("tammaAi.signIn.pending")}</p>
        {#if verifyLink}
          <a class="btn btn-sm btn-primary self-start" href={verifyLink} target="_blank" rel="noopener noreferrer" data-testid="tamma-ai-verify-link"><Icon name="external" size={13} />{i18n.t("tammaAi.signIn.open")}</a>
        {/if}
        {#if login.userCode}
          {#if verificationPage}
            <div class="flex flex-wrap items-center gap-2">
              <p class="min-w-0 select-text break-words text-xs text-muted">{i18n.t("tammaAi.signIn.fallback", { page: verificationPage })}</p>
              <button type="button" class="btn btn-sm" onclick={copyVerificationPage}>{i18n.t("tammaAi.signIn.copyAddress")}</button>
            </div>
          {:else}
            <p class="text-xs text-muted">{i18n.t("tammaAi.signIn.code")}</p>
          {/if}
          <output class="self-start rounded-md bg-surface-2 px-3 py-1.5 font-mono text-2xl font-semibold tracking-widest" dir="ltr" data-testid="tamma-ai-user-code">{login.userCode}</output>
        {/if}
        <p class="text-xs text-muted" aria-live="polite">{i18n.t("tammaAi.signIn.waiting")}</p>
        <button type="button" class="btn btn-sm self-start" onclick={() => tammaAi.cancelSignIn()} data-testid="tamma-ai-sign-in-cancel"><Icon name="x" size={13} />{i18n.t("tammaAi.signIn.cancel")}</button>
      {:else}
        <p class="text-xs text-muted">{i18n.t("tammaAi.signIn.body")}</p>
        {#if login && login.status !== "completed"}
          <p class="text-xs text-warn" role="status" data-testid="tamma-ai-sign-in-result" data-status={login.status}>
            {login.status === "failed" ? i18n.t("tammaAi.signIn.failed", { code: login.detail ?? "BRAIN.LOCAL_STATE" }) : i18n.t(`tammaAi.signIn.${login.status}`)}
          </p>
        {/if}
        <button type="button" class="btn btn-sm btn-primary self-start" disabled={tammaAi.busy} onclick={() => tammaAi.signIn()} data-testid="tamma-ai-sign-in"><Icon name="key" size={13} />{i18n.t("tammaAi.signIn")}</button>
        <p class="text-xs text-faint">{i18n.t("tammaAi.signIn.cliHint")} <code class="font-mono" dir="ltr">tamma ai login</code></p>
      {/if}
    </div>

    <div class="flex flex-wrap gap-2">
      {#if paid && st.signedIn && !st.registered}
        <button type="button" class="btn btn-sm btn-primary" disabled={tammaAi.busy} onclick={() => tammaAi.register()} data-testid="tamma-ai-register"><Icon name="key" size={13} />{i18n.t("tammaAi.register")}</button>
      {/if}
      {#if paid && st.registered}
        <button type="button" class="btn btn-sm" disabled={tammaAi.busy} onclick={() => tammaAi.revoke()} data-testid="tamma-ai-revoke"><Icon name="shield" size={13} />{i18n.t("tammaAi.revoke")}</button>
      {/if}
    </div>

    {#if st.signedIn}
      <div class="flex flex-col gap-3 rounded-md border border-border p-3" data-testid="tamma-ai-run-section" aria-labelledby="prefs-tamma-ai-run">
        <div>
          <h3 id="prefs-tamma-ai-run" class="text-xs font-semibold">{i18n.t("tammaAi.run.title")}</h3>
          <p class="mt-0.5 text-xs text-muted">{i18n.t("tammaAi.run.body")}</p>
        </div>

        {#if !paid}
          <p class="text-xs text-warn" data-testid="tamma-ai-run-prereq">{i18n.t("tammaAi.run.prereqEnable")}</p>
        {:else if !st.registered}
          <p class="text-xs text-warn" data-testid="tamma-ai-run-prereq">{i18n.t("tammaAi.run.prereqRegister")}</p>
        {/if}

        <form class="flex flex-col gap-2.5 text-xs" onsubmit={submitRun} novalidate data-testid="tamma-ai-run-form">
          <div class="flex flex-col gap-1">
            <label for="tamma-ai-workflow-id" class="font-medium">{i18n.t("tammaAi.run.workflowId")}</label>
            <input
              id="tamma-ai-workflow-id"
              type="text"
              class="field font-mono"
              dir="ltr"
              list="tamma-ai-workflows"
              aria-describedby="tamma-ai-workflow-id-hint"
              bind:value={workflowId}
              data-testid="tamma-ai-workflow-input"
            />
            <datalist id="tamma-ai-workflows">
              <option value="feature.v1"></option>
              <option value="bugfix.v1"></option>
              <option value="review.v1"></option>
            </datalist>
            <p id="tamma-ai-workflow-id-hint" class="text-faint">{i18n.t("tammaAi.run.workflowIdHint")}</p>
          </div>

          <div class="flex flex-col gap-1">
            <label for="tamma-ai-run-title" class="font-medium">{i18n.t("tammaAi.run.issueTitle")}</label>
            <input
              id="tamma-ai-run-title"
              type="text"
              class="field"
              maxlength={MAX_RUN_TITLE_CHARS}
              placeholder={i18n.t("tammaAi.run.issueTitlePlaceholder")}
              required
              bind:value={title}
              data-testid="tamma-ai-title-input"
            />
          </div>

          <div class="flex flex-col gap-1">
            <label for="tamma-ai-run-summary" class="font-medium">{i18n.t("tammaAi.run.summary")}</label>
            <textarea
              id="tamma-ai-run-summary"
              class="field !h-auto py-1.5"
              rows={3}
              maxlength={MAX_RUN_SUMMARY_CHARS}
              placeholder={i18n.t("tammaAi.run.summaryPlaceholder")}
              bind:value={summary}
              data-testid="tamma-ai-summary-input"
            ></textarea>
          </div>

          <div class="flex flex-col gap-1">
            <label for="tamma-ai-run-labels" class="font-medium">{i18n.t("tammaAi.run.labels")}</label>
            <input
              id="tamma-ai-run-labels"
              type="text"
              class="field"
              placeholder={i18n.t("tammaAi.run.labelsPlaceholder")}
              aria-describedby="tamma-ai-run-labels-hint"
              bind:value={labelsInput}
              data-testid="tamma-ai-labels-input"
            />
            <p id="tamma-ai-run-labels-hint" class="text-faint">{i18n.t("tammaAi.run.labelsHint")}</p>
          </div>

          <div class="flex flex-col gap-1.5 rounded-md border border-border bg-surface-2 p-2.5" data-testid="tamma-ai-send-confirm">
            <p class="font-medium">{i18n.t("tammaAi.run.disclosureTitle")}</p>
            <p class="text-muted">{i18n.t("tammaAi.run.disclosureBody", { url: st.brainUrl || "Tamma AI" })}</p>
            <label class="mt-0.5 flex items-start gap-2">
              <input
                type="checkbox"
                class="mt-0.5 accent-[var(--color-accent)]"
                bind:checked={confirmed}
                data-testid="tamma-ai-confirm-checkbox"
              />
              <span>{i18n.t("tammaAi.run.confirm")}</span>
            </label>
          </div>

          {#if formError}
            <p class="text-danger" role="alert" data-testid="tamma-ai-run-validation">{formError}</p>
          {/if}

          <button type="submit" class="btn btn-sm btn-primary self-start" disabled={!canSubmitRun} data-testid="tamma-ai-run-submit">
            <Icon name="sparkles" size={13} />{tammaAi.busy ? i18n.t("tammaAi.run.starting") : i18n.t("tammaAi.run.start")}
          </button>
        </form>

        {#if tammaAi.lastRun}
          {@const run = tammaAi.lastRun}
          <div class="flex flex-col gap-2 rounded-md border border-border bg-surface-2 p-2.5 text-xs" aria-live="polite" data-testid="tamma-ai-run-status">
            <div class="flex flex-wrap items-center gap-2">
              <span class="font-semibold">{i18n.t("tammaAi.run.statusHeading")}</span>
              <span class="chip" data-testid="tamma-ai-run-state" data-status={run.status}>
                {i18n.t(runStatusKey(run.status) as MessageKey)}
              </span>
            </div>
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
      </div>
    {/if}
  {:else}
    <p class="text-xs text-faint" data-testid="tamma-ai-unavailable">{i18n.t("tammaAi.unavailable")}</p>
  {/if}

  {#if tammaAi.failure}
    {@const g = tammaAi.failure.guidance}
    <div class="flex items-start gap-2 rounded-md border border-line bg-surface-2 p-2.5 text-xs" role="alert" data-testid="tamma-ai-guidance" data-code={tammaAi.failure.code}>
      <Icon name="info" size={14} class="mt-px shrink-0 text-warn" />
      <p>{g ? i18n.t(`tammaAi.guide.${g}`) : i18n.t("tammaAi.guide.generic", { message: tammaAi.failure.message })}</p>
    </div>
  {/if}
</section>
