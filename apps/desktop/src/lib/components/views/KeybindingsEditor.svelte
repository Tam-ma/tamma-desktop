<!--
  Settings → Keybindings (D5-6). Every shortcut is rebindable: press "Change",
  then the new chord. Chords owned by another action are refused with the
  conflicting action named; bindings persist locally and can be reset one by
  one or all at once. Escape cancels recording.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { DEFAULT_BINDINGS, SHORTCUT_ACTIONS, chordFromEvent, chordLabel, isMacPlatform, shortcutTitle, type ShortcutAction } from "../../keybindings";
  import { ui } from "../../stores/ui.svelte";

  const isMac = typeof navigator !== "undefined" && isMacPlatform(navigator.userAgent);
  let recording = $state<ShortcutAction | null>(null);
  let message = $state<{ level: "error" | "info"; text: string } | null>(null);

  const rows = $derived.by(() => {
    void ui.keysVersion;
    return SHORTCUT_ACTIONS.map((a) => ({ action: a, title: shortcutTitle(a), label: ui.keys.label(a, isMac), custom: ui.keys.isCustom(a), fallback: chordLabel(DEFAULT_BINDINGS[a], isMac) }));
  });

  function onKeydown(e: KeyboardEvent): void {
    if (!recording) return;
    e.preventDefault();
    e.stopPropagation();
    if (e.key === "Escape") {
      recording = null;
      message = null;
      return;
    }
    const chord = chordFromEvent(e, isMac);
    if (!chord) return; // lone modifier: keep listening
    const action = recording;
    const r = ui.setBinding(action, chord);
    if (r.ok) {
      message = { level: "info", text: i18n.t("keys.changed", { action: shortcutTitle(action), keys: i18n.ltr(chordLabel(chord, isMac)) }) };
      recording = null;
    } else if (r.reason === "conflict") {
      message = { level: "error", text: i18n.t("keys.conflict", { keys: i18n.ltr(chordLabel(chord, isMac)), action: shortcutTitle(r.with) }) };
    } else {
      message = { level: "error", text: i18n.t("keys.invalid") };
    }
  }
</script>

<svelte:window onkeydowncapture={onKeydown} />

<div class="mx-auto max-w-2xl p-5" data-testid="keybindings-editor">
  <div class="mb-3 flex items-center gap-2">
    <p class="flex-1 text-xs text-muted">{i18n.t("keys.note")}</p>
    <button type="button" class="btn btn-sm btn-ghost" onclick={() => { ui.resetBindings(); message = { level: "info", text: i18n.t("keys.resetAllDone") }; }}>{i18n.t("keys.resetAll")}</button>
  </div>
  {#if message}
    <p class="mb-3 rounded-md border px-3 py-2 text-xs {message.level === 'error' ? 'border-danger/50 text-danger' : 'border-line text-muted'}" role={message.level === "error" ? "alert" : "status"} data-testid="keybinding-message">{message.text}</p>
  {/if}
  <table class="w-full text-sm">
    <thead>
      <tr class="text-start text-2xs text-muted">
        <th class="py-1.5 text-start font-semibold">{i18n.t("keys.action")}</th>
        <th class="py-1.5 text-start font-semibold">{i18n.t("keys.shortcut")}</th>
        <th class="py-1.5"><span class="sr-only">{i18n.t("keys.controls")}</span></th>
      </tr>
    </thead>
    <tbody>
      {#each rows as row (row.action)}
        <tr class="border-t border-line" data-action={row.action}>
          <td class="py-2">{row.title}</td>
          <td class="py-2">
            {#if recording === row.action}
              <span class="kbd animate-pulse" aria-live="polite">{i18n.t("keys.recording")}</span>
            {:else}
              <kbd class="kbd" data-testid="binding-{row.action}">{row.label}</kbd>
              {#if row.custom}<span class="ms-1.5 text-2xs text-muted">{i18n.t("keys.default", { keys: i18n.ltr(row.fallback) })}</span>{/if}
            {/if}
          </td>
          <td class="py-2 text-end whitespace-nowrap">
            <button type="button" class="btn btn-sm btn-ghost" aria-label={i18n.t("keys.changeFor", { action: row.title })} onclick={() => { recording = row.action; message = null; }}>{i18n.t("keys.change")}</button>
            <button type="button" class="btn btn-sm btn-ghost" disabled={!row.custom} aria-label={i18n.t("keys.resetFor", { action: row.title })} onclick={() => ui.resetBindings(row.action)}>{i18n.t("common.reset")}</button>
          </td>
        </tr>
      {/each}
    </tbody>
  </table>
</div>
