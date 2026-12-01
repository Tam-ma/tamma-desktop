<script lang="ts">
  import { toTransportError } from "../../../ipc/transport";
  import { invoke } from "@tauri-apps/api/core";
  import { t } from "../../../i18n/i18n.svelte";
  import type { AccountHome } from "../../../ipc/daemon-ops";

  let { home = $bindable<AccountHome>("system"), custom }: { home?: AccountHome; custom: boolean } = $props();
  let error = $state("");
  function selectMode(value: string) {
    error = "";
    if (value === "custom") home = {custom: ""};
    else if (value === "system" || value === "isolated") home = value;
  }

  async function browse() {
    try {
      error = "";
      const path = await invoke<string | null>("pick_account_folder");
      if (path) home = { custom: path };
    } catch (e) {
      error = toTransportError(e).message;
    }
  }
</script>

<div class="flex flex-col gap-2 text-xs">
  <label class="flex flex-col gap-1">
    {t("provider.folder")}
    <select class="field" value={typeof home === "string" ? home : "custom"}
      onchange={(e) => selectMode(e.currentTarget.value)}>
      <option value="system">{t("provider.system")}</option>
      <option value="isolated">{t("provider.isolated")}</option>
      {#if custom}<option value="custom">{t("provider.custom")}</option>{/if}
    </select>
  </label>
  {#if typeof home === "object"}
    <div class="flex gap-2">
      <input class="field flex-1 font-mono" aria-label={t("provider.path")} value={home.custom}
        oninput={(e) => home = {custom: e.currentTarget.value}} />
      <button type="button" class="btn btn-sm" onclick={browse}>{t("provider.browse")}</button>
    </div>
  {/if}
  {#if error}<p role="alert" class="text-danger">{error}</p>{/if}
</div>
