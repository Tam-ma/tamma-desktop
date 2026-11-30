<script lang="ts">
  import { version } from "../../../../package.json";
  import { i18n } from "../../i18n/i18n.svelte";
  import { updates } from "../../stores/updates.svelte";
</script>

<section class="mx-auto grid max-w-3xl gap-3 p-5" aria-labelledby="updates-title">
  <h2 id="updates-title" class="text-lg font-semibold">{i18n.t("updates.title")}</h2>
  <p>{i18n.t("updates.version", { version })}</p>
  <div aria-live="polite" aria-atomic="true">
    {#if updates.phase === "current"}
      {i18n.t("updates.current")}
    {:else if updates.phase === "available" && updates.release}
      {i18n.t("updates.available", { version: updates.release.version })}
      <p dir="auto" class="whitespace-pre-wrap break-words">{updates.release.notes ?? ""}</p>
    {:else if updates.phase === "confirm"}
      {updates.working === 1 ? i18n.t("updates.one") : i18n.t("updates.busy", { count: updates.working })}
    {:else if updates.phase === "error"}
      {i18n.t(`updates.error.${updates.failed}`)}
    {:else if updates.phase !== "idle" && updates.phase !== "available"}
      {i18n.t(`updates.${updates.phase}`)}
    {/if}
  </div>
  <div class="flex items-center gap-2">
    {#if updates.phase === "idle" || updates.phase === "current"}
      <button class="btn" onclick={() => updates.check()}>{i18n.t("updates.check")}</button>
    {:else if updates.phase === "available"}
      <button class="btn" onclick={() => updates.download()}>{i18n.t(updates.release?.manual ? "updates.link" : "updates.download")}</button>
    {:else if updates.phase === "downloading"}
      <progress aria-label={i18n.t("updates.downloading")} max="100" value={updates.percent ?? undefined}></progress>
      {updates.percent === null ? "" : `${updates.percent}%`}
    {:else if updates.phase === "ready" || updates.phase === "confirm"}
      <button class="btn" onclick={() => updates.install()}>{i18n.t(updates.phase === "ready" ? "updates.restart" : "updates.update")}</button>
      {#if updates.phase === "confirm"}
        <button class="btn" onclick={() => { updates.phase = "ready"; }}>{i18n.t("updates.later")}</button>
      {/if}
    {:else if updates.phase === "error"}
      <button class="btn" onclick={() => updates.retry()}>{i18n.t("updates.retry")}</button>
    {/if}
  </div>
</section>
