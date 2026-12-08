<script lang="ts">
  import { plainText } from "../../../text-entry";
  import { toTransportError } from "../../../ipc/transport";
  import { invoke } from "@tauri-apps/api/core";
  import { t } from "../../../i18n/i18n.svelte";
  import type { AccountHome } from "../../../ipc/daemon-ops";

  import { daemon } from "../../../stores/daemon.svelte";
  import type { FolderAccount } from "./AddProviderInstanceDialog.logic";
  import { sameHome, usedByOther, type ExistingSignIn } from "./existingSignIns.svelte";

  let {
    home = $bindable<AccountHome>("system"),
    custom,
    toolName = "",
    normalFolder = null,
    normalInUse = null,
    signIns = [],
    instanceId,
    onPick,
  }: {
    home?: AccountHome;
    custom: boolean;
    /** Short tool name for messages, e.g. "Claude". */
    toolName?: string;
    /** The folder "Normal sign-in" uses, e.g. "~/.claude", and what redirects it, if anything. */
    normalFolder?: { folder: string; source: string | null } | null;
    /** Another account that already signs in through this tool's normal folder. */
    normalInUse?: FolderAccount | null;
    /** Sign-ins already on this computer that this tool can use. */
    signIns?: readonly ExistingSignIn[];
    /** The account being edited, so its own sign-in isn't shown as taken. */
    instanceId?: string | undefined;
    /** Called when the person picks something (not when the choice is set for them). */
    onPick?: (() => void) | undefined;
  } = $props();
  const uid = $props.id();
  // Only the macOS picker can list hidden (dot) folders.
  const pickerHidesDotFolders = $derived(daemon.connection.platform !== "macos");
  let error = $state("");
  let other = $state(false);

  const found = $derived(signIns.findIndex((s) => sameHome(s.home, home)));
  const choice = $derived(
    !other && found >= 0 ? `found:${found}` : !other && home === "isolated" ? "separate" : "other",
  );

  function label(s: ExistingSignIn): string {
    if (s.savedKey) return t("signIn.savedKey", { tool: toolName });
    if (s.home === "system") {
      return s.email ? t("signIn.existing", { tool: toolName, email: s.email }) : t("signIn.existingNoEmail", { tool: toolName });
    }
    return s.email
      ? t("signIn.existingAt", { tool: toolName, email: s.email, folder: s.folder })
      : t("signIn.existingAtNoEmail", { tool: toolName, folder: s.folder });
  }

  function useSignIn(s: ExistingSignIn) {
    error = "";
    other = false;
    home = typeof s.home === "object" ? { custom: s.home.custom } : s.home;
    onPick?.();
  }

  function useSeparate() {
    error = "";
    other = false;
    home = "isolated";
    onPick?.();
  }

  function useOther() {
    error = "";
    other = true;
    if (custom) home = { custom: "" };
    onPick?.();
  }

  function selectMode(value: string) {
    error = "";
    if (value === "custom") home = {custom: ""};
    else if (value === "system" || value === "isolated") home = value;
    onPick?.();
  }

  async function browse() {
    try {
      error = "";
      const path = await invoke<string | null>("pick_account_folder");
      if (path) {
        home = { custom: path };
        onPick?.();
      }
    } catch (e) {
      error = toTransportError(e).message;
    }
  }
</script>

<div class="flex flex-col gap-2 text-xs">
  {#if signIns.length > 0}
    <fieldset class="flex flex-col gap-1.5" data-testid="sign-in-choice">
      <legend class="mb-1">{t("signIn.title")}</legend>
      {#each signIns as s, i (`${s.variable}:${s.folder}`)}
        {@const taken = usedByOther(s, instanceId)}
        <label class="flex items-start gap-2 {taken ? 'text-muted' : ''}">
          <input type="radio" name="{uid}-sign-in" class="mt-0.5" checked={choice === `found:${i}`} disabled={taken}
            aria-describedby={taken ? `${uid}-used-${i}` : undefined}
            data-testid="sign-in-existing-{i}" onchange={() => useSignIn(s)} />
          <span class="flex flex-col">
            <span>{label(s)}</span>
            {#if taken && s.usedBy}
              <span id="{uid}-used-{i}" data-testid="sign-in-used-{i}">{t("signIn.usedBy", { name: s.usedBy.displayName })}</span>
            {/if}
          </span>
        </label>
      {/each}
      <label class="flex items-start gap-2">
        <input type="radio" name="{uid}-sign-in" class="mt-0.5" checked={choice === "separate"}
          data-testid="sign-in-separate" onchange={useSeparate} />
        <span>{t("signIn.separate")}</span>
      </label>
      <label class="flex items-start gap-2">
        <input type="radio" name="{uid}-sign-in" class="mt-0.5" checked={choice === "other"}
          data-testid="sign-in-other" onchange={useOther} />
        <span>{t("signIn.other")}</span>
      </label>
    </fieldset>
    {#if choice.startsWith("found:")}
      <p class="text-muted" data-testid="sign-in-hint">{t("signIn.existingHint")}</p>
    {:else if choice === "separate"}
      <p class="text-muted" data-testid="sign-in-hint">{t("signIn.separateHint")}</p>
    {/if}
  {/if}
  {#if signIns.length === 0 || choice === "other"}
    <label class="flex flex-col gap-1">
      {t("provider.folder")}
      <select data-testid="account-folder-mode" class="field" value={typeof home === "string" ? home : "custom"}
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
        <input {...plainText} data-testid="account-folder-path" class="field flex-1 font-mono" aria-label={t("provider.path")} value={home.custom}
          oninput={(e) => { home = {custom: e.currentTarget.value}; onPick?.(); }} />
        <button data-testid="account-folder-browse" type="button" class="btn btn-sm" onclick={browse}>{t("provider.browse")}</button>
      </div>
      {#if pickerHidesDotFolders}<p class="text-muted">{t("provider.hiddenFolderHint")}</p>{/if}
    {/if}
  {/if}
  {#if error}<p role="alert" class="text-danger">{error}</p>{/if}
</div>
