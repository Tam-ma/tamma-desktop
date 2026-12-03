<!--
  Settings → Keybindings (D5-6). Every shortcut is rebindable: press "Change",
  then the new chord. Chords owned by another action are refused with the
  conflicting action named; bindings persist locally and can be reset one by
  one or all at once. Escape cancels recording.
-->
<script lang="ts">
  import { DEFAULT_BINDINGS, SHORTCUT_ACTIONS, SHORTCUT_TITLES, chordFromEvent, chordLabel, isMacPlatform, type ShortcutAction } from "../../keybindings";
  import { windowChrome } from "../../shell/window-chrome.svelte";
  import { ui } from "../../stores/ui.svelte";

  const isMac = typeof navigator !== "undefined" && isMacPlatform(navigator.userAgent);
  let recording = $state<ShortcutAction | null>(null);
  let message = $state<{ level: "error" | "info"; text: string } | null>(null);

  const rows = $derived.by(() => {
    void ui.keysVersion;
    return SHORTCUT_ACTIONS.filter(a => a !== "openFileMenu" || windowChrome.customControls).map((a) => ({ action: a, title: SHORTCUT_TITLES[a], label: ui.keys.label(a, isMac), custom: ui.keys.isCustom(a), fallback: chordLabel(DEFAULT_BINDINGS[a], isMac) }));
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
      message = { level: "info", text: `${SHORTCUT_TITLES[action]} is now ${chordLabel(chord, isMac)}.` };
      recording = null;
    } else if (r.reason === "conflict") {
      message = { level: "error", text: `${chordLabel(chord, isMac)} is already used by “${SHORTCUT_TITLES[r.with]}”. Pick another chord or reset that one first.` };
    } else {
      message = { level: "error", text: "Use a modifier (⌘/Ctrl, Alt) with a letter, digit or symbol — or a function key." };
    }
  }
</script>

<svelte:window onkeydowncapture={onKeydown} />

<div class="mx-auto max-w-2xl p-5" data-testid="keybindings-editor">
  <div class="mb-3 flex items-center gap-2">
    <p class="flex-1 text-xs text-muted">Shortcuts are stored on this device. ⌘ means Ctrl on Windows and Linux.</p>
    <button type="button" class="btn btn-sm btn-ghost" onclick={() => { ui.resetBindings(); message = { level: "info", text: "All shortcuts reset to defaults." }; }} data-testid="bindings-reset-all">Reset all</button>
  </div>
  {#if message}
    <p class="mb-3 rounded-md border px-3 py-2 text-xs {message.level === 'error' ? 'border-danger/50 text-danger' : 'border-line text-muted'}" role={message.level === "error" ? "alert" : "status"} data-testid="keybinding-message">{message.text}</p>
  {/if}
  <table class="w-full text-sm">
    <thead>
      <tr class="text-left text-2xs text-muted">
        <th class="py-1.5 font-semibold">Action</th>
        <th class="py-1.5 font-semibold">Shortcut</th>
        <th class="py-1.5"><span class="sr-only">Controls</span></th>
      </tr>
    </thead>
    <tbody>
      {#each rows as row (row.action)}
        <tr class="border-t border-line" data-action={row.action}>
          <td class="py-2">{row.title}</td>
          <td class="py-2">
            {#if recording === row.action}
              <span class="kbd animate-pulse" aria-live="polite">Press keys…</span>
            {:else}
              <span class="kbd" data-testid="binding-{row.action}">{row.label}</span>
              {#if row.custom}<span class="ml-1.5 text-2xs text-muted">(default {row.fallback})</span>{/if}
            {/if}
          </td>
          <td class="py-2 text-right whitespace-nowrap">
            <button type="button" class="btn btn-sm btn-ghost" aria-label="Change shortcut for {row.title}" data-testid="binding-change-{row.action}" onclick={() => { recording = row.action; message = null; }}>Change</button>
            <button type="button" class="btn btn-sm btn-ghost" disabled={!row.custom} aria-label="Reset shortcut for {row.title}" data-testid="binding-reset-{row.action}" onclick={() => ui.resetBindings(row.action)}>Reset</button>
          </td>
        </tr>
      {/each}
    </tbody>
  </table>
</div>
