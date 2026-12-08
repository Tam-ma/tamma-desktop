<!--
  H6 caller-info card: a site an agent reached asked who is calling (it set a cookie,
  redirected, or asked to sign in), so Tamma put it on the project's warn or block list.
  Shown every time. The event names no site; Settings → Automation → Sites and secrets does.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import type { MessageKey } from "../../i18n/catalog.en";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import type { CallerInfoNotice } from "../../usage/provider-setup";
  import Icon from "../primitives/Icon.svelte";

  let { notice }: { notice: CallerInfoNotice } = $props();

  const REASON_KEY: Record<string, MessageKey> = {
    set_cookie: "netHosts.reason.set_cookie",
    redirect: "netHosts.reason.redirect",
    auth_challenge: "netHosts.reason.auth_challenge",
    flagged_send: "netHosts.reason.flagged_send",
  };
  const headingId = $props.id();
  const blocked = $derived(notice.list === "block");
  const reason = $derived(i18n.t(REASON_KEY[notice.reason] ?? "netHosts.reason.auth_challenge"));
</script>

<div class="my-1.5 rounded-lg border {blocked ? 'border-danger/50' : 'border-warn/50'} bg-surface-2 px-3 py-2 text-xs" role="group" aria-labelledby={headingId} data-testid="caller-info-card" data-list={notice.list}>
  <p id={headingId} class="flex items-center gap-1.5 font-medium">
    <Icon name="shield" size={13} class="shrink-0 {blocked ? 'text-danger' : 'text-warn'}" />
    {i18n.t(blocked ? "callerInfo.title.block" : "callerInfo.title.warn")}
  </p>
  <p class="mt-1 text-muted" data-testid="caller-info-body">
    {i18n.t(blocked ? "callerInfo.body.block" : "callerInfo.body.warn", { reason })}
  </p>
  <div class="mt-2 flex flex-wrap items-center gap-2">
    <button type="button" class="btn btn-sm" data-testid="caller-info-review" onclick={() => ui.showSettings("automation", "net-hosts")}>{i18n.t("callerInfo.review")}</button>
    <button type="button" class="btn btn-sm btn-ghost" data-testid="caller-info-dismiss" onclick={() => daemon.dismissCallerInfo(notice.id)}>{i18n.t("callerInfo.dismiss")}</button>
  </div>
</div>
