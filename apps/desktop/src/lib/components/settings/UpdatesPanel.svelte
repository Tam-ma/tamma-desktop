<script lang="ts">
  import { version } from "../../../../package.json";
  import { i18n } from "../../i18n/i18n.svelte";
  import { updates } from "../../stores/updates.svelte";
  import Toggle from "../primitives/Toggle.svelte";
</script>

<section class="card flex flex-col gap-2.5 p-4" aria-labelledby="updates-title">
  <h2 id="updates-title" class="text-[13px] font-semibold">{i18n.t("updates.title")}</h2>
  <p class="text-xs text-muted">{i18n.t("updates.version", { version })}</p>
  <div class="text-[13px]" aria-live="polite" aria-atomic="true">
    {#if updates.phase === "current"}
      {i18n.t("updates.current")}
    {:else if updates.phase === "available" && updates.release}
      {i18n.t("updates.available", { version: updates.release.version })}
      <p dir="auto" class="mt-1 text-xs break-words whitespace-pre-wrap text-muted">{updates.release.notes ?? ""}</p>
    {:else if updates.phase === "error"}
      {i18n.t(`updates.error.${updates.failed}`)}
    {:else if updates.phase !== "confirm" && updates.phase !== "idle" && updates.phase !== "available"}
      {i18n.t(`updates.${updates.phase}`)}
    {/if}
  </div>
  <div class="flex items-center gap-2">
    {#if updates.phase === "idle" || updates.phase === "current"}
      <button class="btn" onclick={() => updates.check()} data-testid="updates-check">{i18n.t("updates.check")}</button>
    {:else if updates.phase === "available"}
      <button class="btn" onclick={() => updates.download()} data-testid="updates-download">{i18n.t(updates.release?.manual ? "updates.link" : "updates.download")}</button>
    {:else if updates.phase === "downloading"}
      <progress aria-label={i18n.t("updates.downloading")} max="100" value={updates.percent ?? undefined}></progress>
      {updates.percent === null ? "" : `${updates.percent}%`}
    {:else if updates.phase === "ready"}
      <button class="btn" onclick={() => updates.install()} data-testid="updates-install">{i18n.t("updates.restart")}</button>
    {:else if updates.phase === "error"}
      <button class="btn" onclick={() => updates.retry()} data-testid="updates-retry">{i18n.t("updates.retry")}</button>
    {/if}
  </div>
  <div class="border-t border-line pt-2.5">
    <Toggle
      testId="updates-auto-check"
      label={i18n.t("updates.autoCheck")}
      hint={i18n.t("updates.autoCheck.hint")}
      checked={updates.autoCheck}
      onchange={(v) => updates.setAutoCheck(v)}
    />
  </div>
</section>
