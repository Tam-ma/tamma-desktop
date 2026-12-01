<script lang="ts">
  import { toTransportError } from "../../../ipc/transport";
  import { invoke } from "@tauri-apps/api/core";
  import { t } from "../../../i18n/i18n.svelte";
  import type { AccountHome } from "../../../ipc/daemon-ops";

  import { daemon } from "../../../stores/daemon.svelte";
  import type { FolderAccount } from "./AddProviderInstanceDialog.logic";

  let { home = $bindable<AccountHome>("system"), custom, toolName = "", normalFolder = null, normalInUse = null }: {
    home?: AccountHome;
    custom: boolean;
    /** Short tool name for messages, e.g. "Claude". */
    toolName?: string;
    /** The folder "Normal sign-in" uses, e.g. "~/.claude", and what redirects it, if anything. */
    normalFolder?: { folder: string; source: string | null } | null;
    /** Another account that already signs in through this tool's normal folder. */
    normalInUse?: FolderAccount | null;
  } = $props();
  const uid = $props.id();
  // Only the macOS picker can list hidden (dot) folders.
  const pickerHidesDotFolders = $derived(daemon.connection.platform !== "macos");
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
      aria-describedby={normalInUse ? `${uid}-in-use` : undefined}
      onchange={(e) => selectMode(e.currentTarget.value)}>
      {#if normalInUse}
        <option value="system" disabled>{t("provider.systemInUse", { name: normalInUse.displayName })}</option>
      {:else}
        <option value="system">{normalFolder
          ? normalFolder.source
            ? t("provider.systemAtFrom", { folder: normalFolder.folder, source: normalFolder.source })
            : t("provider.systemAt", { folder: normalFolder.folder })
          : t("provider.system")}</option>
      {/if}
      <option value="isolated">{t("provider.isolated")}</option>
      {#if custom}<option value="custom">{t("provider.custom")}</option>{/if}
    </select>
  </label>
  {#if normalInUse}
    <p id="{uid}-in-use" class="text-muted" data-testid="normal-folder-in-use">
      {normalInUse.accountFolder
        ? t("provider.systemInUseHint", { tool: toolName, name: normalInUse.displayName, folder: normalInUse.accountFolder })
        : t("provider.systemInUseHintNoFolder", { tool: toolName, name: normalInUse.displayName })}
    </p>
  {/if}
  {#if typeof home === "object"}
    <div class="flex gap-2">
      <input class="field flex-1 font-mono" aria-label={t("provider.path")} value={home.custom}
        oninput={(e) => home = {custom: e.currentTarget.value}} />
      <button type="button" class="btn btn-sm" onclick={browse}>{t("provider.browse")}</button>
    </div>
    {#if pickerHidesDotFolders}<p class="text-muted">{t("provider.hiddenFolderHint")}</p>{/if}
  {/if}
  {#if error}<p role="alert" class="text-danger">{error}</p>{/if}
</div>
