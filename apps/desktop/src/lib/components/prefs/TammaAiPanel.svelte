<!--
  Tamma AI (Wave 14C): the Free / Tamma AI mode switch, Brain connection, device identity and
  revocation, with inline guidance for ENTITLEMENT.TAMMA_AI_REQUIRED and
  WORKFLOW.VERSION_RETIRED. No credential is ever entered here: sign-in happens with
  `tamma ai login --token-stdin`, inside tammad.
-->
<script lang="ts">
  import { tammaAi } from "../../brain/brain.svelte";
  import { shortThumb } from "../../brain/tamma-ai";
  import { i18n } from "../../i18n/i18n.svelte";
  import Icon from "../primitives/Icon.svelte";

  $effect(() => {
    void tammaAi.refresh();
  });

  const st = $derived(tammaAi.status);
  const paid = $derived(st?.enabled ?? false);
</script>

<section class="card flex flex-col gap-3 p-4" aria-labelledby="prefs-tamma-ai" data-testid="tamma-ai-panel">
  <h2 id="prefs-tamma-ai" class="flex items-center gap-2 text-sm font-semibold"><Icon name="sparkles" size={15} class="text-accent" />{i18n.t("tammaAi.title")}</h2>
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
      <dt class="text-muted">{i18n.t("tammaAi.url")}</dt>
      <dd class="truncate font-mono" dir="ltr" title={st.brainUrl}>{st.brainUrl}</dd>
      <dt class="text-muted">{i18n.t("tammaAi.device")}</dt>
      <dd class="truncate font-mono" dir="ltr" data-testid="tamma-ai-device">{st.deviceId}</dd>
      <dt class="text-muted">{i18n.t("tammaAi.thumbprint")}</dt>
      <dd class="font-mono" dir="ltr" title={st.thumbprint}>{shortThumb(st.thumbprint)}</dd>
      <dt class="text-muted">{i18n.t("tammaAi.registered")}</dt>
      <dd data-testid="tamma-ai-registered">{st.registered ? i18n.t("tammaAi.yes") : i18n.t("tammaAi.no")}</dd>
    </dl>

    {#if paid && !st.signedIn}
      <p class="text-xs text-muted">{i18n.t("tammaAi.signInHint")} <code class="font-mono" dir="ltr">tamma ai login --token-stdin</code></p>
    {/if}

    <div class="flex flex-wrap gap-2">
      {#if paid && st.signedIn && !st.registered}
        <button type="button" class="btn btn-sm btn-primary" disabled={tammaAi.busy} onclick={() => tammaAi.register()} data-testid="tamma-ai-register"><Icon name="key" size={13} />{i18n.t("tammaAi.register")}</button>
      {/if}
      {#if paid && st.registered}
        <button type="button" class="btn btn-sm" disabled={tammaAi.busy} onclick={() => tammaAi.revoke()} data-testid="tamma-ai-revoke"><Icon name="shield" size={13} />{i18n.t("tammaAi.revoke")}</button>
      {/if}
    </div>
  {:else}
    <p class="text-xs text-faint" data-testid="tamma-ai-unavailable">{i18n.t("tammaAi.unavailable")}</p>
  {/if}

  {#if tammaAi.failure}
    {@const g = tammaAi.failure.guidance}
    <div class="flex items-start gap-2 rounded-md border border-border bg-surface-2 p-2.5 text-xs" role="alert" data-testid="tamma-ai-guidance" data-code={tammaAi.failure.code}>
      <Icon name="info" size={14} class="mt-px shrink-0 text-warn" />
      <p>{g ? i18n.t(`tammaAi.guide.${g}`) : i18n.t("tammaAi.guide.generic", { message: tammaAi.failure.message })}</p>
    </div>
  {/if}
</section>
