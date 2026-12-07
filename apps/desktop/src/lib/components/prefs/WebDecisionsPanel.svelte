<!--
  Decisions on the web (hosted Lawh): an explicit opt-in, off by default, for a signed-in Tamma
  account. The notice says what is sent, what is removed first, where it is stored and for how
  long, before the switch can be turned on. Off (or signed out) nothing is uploaded and decisions
  are answered as cards in the chat. The person can export everything the web copy holds and
  delete it (the workspace's data, or only their own) from here.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { lawhAccess } from "../../lawh/access.svelte";
  import { hostedLawh } from "../../lawh/hosted.svelte";
  import Icon from "../primitives/Icon.svelte";
  import Toggle from "../primitives/Toggle.svelte";

  $effect(() => {
    if (lawhAccess.signedIn) void hostedLawh.loadChoice();
  });

  /** This build has no web address for decisions: nothing can be turned on, exported or
   * deleted (turning it off stays possible). */
  const unavailable = $derived(lawhAccess.signedIn && hostedLawh.status?.configured === false);

  /** The erasure waiting for its confirmation, if any. */
  let confirming = $state<"workspace" | "account" | null>(null);

  async function erase(scope: "workspace" | "account"): Promise<void> {
    confirming = null;
    await hostedLawh.erase(scope);
  }
</script>

<section class="card flex flex-col gap-3 p-4" aria-labelledby="prefs-web-decisions" data-testid="web-decisions-panel" data-on={lawhAccess.on}>
  <h2 id="prefs-web-decisions" class="flex items-center gap-2 text-sm font-semibold"><Icon name="globe" size={15} class="text-faint" />{i18n.t("webDecisions.title")}</h2>
  <div class="flex flex-col gap-1.5 text-xs text-muted" data-testid="web-decisions-notice">
    <p>{i18n.t("webDecisions.body")}</p>
    <p>{i18n.t("webDecisions.minimised")}</p>
    <p>{i18n.t("webDecisions.where")}</p>
  </div>
  <Toggle
    testId="web-decisions-toggle"
    label={i18n.t("webDecisions.toggle")}
    hint={!lawhAccess.signedIn ? i18n.t("webDecisions.signedOut") : lawhAccess.enabled ? i18n.t("webDecisions.onHint") : i18n.t("webDecisions.offHint")}
    checked={lawhAccess.on}
    disabled={!lawhAccess.signedIn || hostedLawh.busy || (unavailable && !lawhAccess.enabled)}
    onchange={(v) => void hostedLawh.setChoice(v)}
  />

  {#if unavailable}
    <p class="text-xs text-muted" role="note" data-testid="web-decisions-unavailable">{i18n.t("webDecisions.unavailable")}</p>
  {/if}

  {#if lawhAccess.signedIn}
    <div class="flex flex-col gap-2 border-t border-line pt-3" data-testid="web-decisions-rights">
      <h3 class="text-xs font-semibold">{i18n.t("webDecisions.yourData")}</h3>
      <div class="flex flex-wrap gap-2">
        <button type="button" class="btn btn-sm" disabled={hostedLawh.busy || unavailable} onclick={() => void hostedLawh.exportData()} data-testid="web-decisions-export"><Icon name="arrowDown" size={13} />{i18n.t("webDecisions.export")}</button>
        <button type="button" class="btn btn-sm" disabled={hostedLawh.busy || unavailable} onclick={() => (confirming = "account")} data-testid="web-decisions-delete-account"><Icon name="x" size={13} />{i18n.t("webDecisions.deleteAccount")}</button>
        <button type="button" class="btn btn-sm" disabled={hostedLawh.busy || unavailable} onclick={() => (confirming = "workspace")} data-testid="web-decisions-delete-workspace"><Icon name="x" size={13} />{i18n.t("webDecisions.deleteWorkspace")}</button>
      </div>
      {#if confirming}
        <div class="flex flex-col gap-2 rounded-md border border-line bg-surface-2 p-2.5 text-xs" role="alertdialog" aria-labelledby="web-decisions-confirm-text" data-testid="web-decisions-confirm" data-scope={confirming}>
          <p id="web-decisions-confirm-text">{i18n.t(confirming === "workspace" ? "webDecisions.confirmWorkspace" : "webDecisions.confirmAccount")}</p>
          <div class="flex gap-2">
            <button type="button" class="btn btn-sm btn-danger" onclick={() => void erase(confirming!)} data-testid="web-decisions-confirm-delete">{i18n.t("webDecisions.confirm")}</button>
            <button type="button" class="btn btn-sm" onclick={() => (confirming = null)} data-testid="web-decisions-confirm-cancel">{i18n.t("webDecisions.cancel")}</button>
          </div>
        </div>
      {/if}
      {#if hostedLawh.exportedTo}
        <p class="select-text break-all text-xs text-ok" role="status" data-testid="web-decisions-exported">{i18n.t("webDecisions.exported", { path: hostedLawh.exportedTo })}</p>
      {/if}
      {#if hostedLawh.nothingHosted}
        <p class="text-xs text-muted" role="status" data-testid="web-decisions-nothing">{i18n.t("webDecisions.nothing")}</p>
      {/if}
      {#if hostedLawh.erased}
        <p class="text-xs text-ok" role="status" data-testid="web-decisions-erased">{i18n.t(hostedLawh.erased === "workspace" ? "webDecisions.erasedWorkspace" : "webDecisions.erasedAccount")}</p>
      {/if}
      {#if hostedLawh.rightsError}
        <p class="text-xs text-warn" role="alert" data-testid="web-decisions-error">{i18n.t("webDecisions.failed", { message: hostedLawh.rightsError })}</p>
      {/if}
    </div>
  {/if}
</section>
