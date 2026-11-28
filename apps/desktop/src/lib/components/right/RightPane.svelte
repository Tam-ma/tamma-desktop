<!--
  Collapsible Right Pane (⌘⇧B): Lawh Decisions · Browser · Simulator · Diff/PR.
  Auto-open (persisted) slides it in on new attention; every tab offers
  "Open Externally ↗" through the native broker (validated host-side).
-->
<script lang="ts">
  import { Switch, Tabs } from "bits-ui";
  import type { ExternalTarget } from "../../ipc/types";
  import { daemon } from "../../stores/daemon.svelte";
  import type { RightTab } from "../../stores/reducer";
  import { ui } from "../../stores/ui.svelte";

  const TABS: { id: RightTab; label: string }[] = [
    { id: "lawh", label: "Lawh Decisions" },
    { id: "browser", label: "Browser" },
    { id: "simulator", label: "Simulator" },
    { id: "diff", label: "Diff / PR" },
  ];

  let externalError = $state<string | null>(null);

  const projectDecisions = $derived(
    daemon.state.decisions.filter((d) => d.projectId === daemon.state.activeProjectId || d.status === "pending"),
  );

  /** What "Open Externally ↗" opens for each tab (null = nothing to open yet). */
  const externalTarget = $derived.by((): ExternalTarget | null => {
    switch (ui.rightTab) {
      case "lawh": {
        const d = daemon.pendingDecisions[0] ?? daemon.state.decisions[0];
        return d ? { kind: "url", url: d.url } : null;
      }
      case "browser":
        return daemon.state.preview ? { kind: "url", url: daemon.state.preview.url } : null;
      case "simulator":
        return daemon.state.simulator?.platform === "ios" ? { kind: "simulator" } : null;
      case "diff":
        return daemon.activeProject?.pr ? { kind: "url", url: daemon.activeProject.pr.url } : null;
    }
  });

  async function openExternally(): Promise<void> {
    const target = externalTarget;
    if (!target) return;
    externalError = null;
    try {
      await daemon.request("open_externally", { target });
    } catch (e) {
      externalError = e instanceof Error ? e.message : String(e);
    }
  }
</script>

<aside class="flex h-full min-h-0 flex-col bg-surface" aria-label="Preview and decisions pane" data-testid="right-pane">
  <Tabs.Root value={ui.rightTab} onValueChange={(v) => ui.setRightTab(v as RightTab)} class="flex min-h-0 flex-1 flex-col">
    <Tabs.List class="flex h-9 shrink-0 items-center gap-0.5 border-b border-border px-1.5">
      {#each TABS as tab (tab.id)}
        <Tabs.Trigger
          value={tab.id}
          class="relative rounded px-2 py-1 text-xs text-muted data-[state=active]:bg-raised data-[state=active]:text-fg"
        >
          {tab.label}
          {#if ui.attentionBadges[tab.id]}<span class="absolute top-0.5 right-0.5 size-1.5 rounded-full bg-accent" aria-label="new"></span>{/if}
        </Tabs.Trigger>
      {/each}
    </Tabs.List>

    <div class="flex shrink-0 items-center gap-2 border-b border-border px-3 py-1.5 text-[11px] text-muted">
      <label class="flex items-center gap-1.5">
        <Switch.Root
          checked={ui.autoOpen}
          onCheckedChange={(v) => ui.setAutoOpen(v)}
          aria-label="Auto-open"
          class="inline-flex h-3.5 w-6 items-center rounded-full bg-raised px-0.5 data-[state=checked]:bg-accent"
        >
          <Switch.Thumb class="block size-2.5 rounded-full bg-fg transition-transform data-[state=checked]:translate-x-2.5" />
        </Switch.Root>
        Auto-open
      </label>
      <button
        type="button"
        class="ml-auto rounded border border-border px-2 py-0.5 hover:text-fg disabled:opacity-40"
        disabled={!externalTarget}
        onclick={() => void openExternally()}
      >Open Externally ↗</button>
    </div>
    {#if externalError}<p class="px-3 py-1 text-[11px] text-danger" role="alert">{externalError}</p>{/if}

    <Tabs.Content value="lawh" class="min-h-0 flex-1 overflow-y-auto p-3">
      {#each projectDecisions as d (d.id)}
        <article class="mb-2 rounded-md border border-border bg-bg p-3 text-xs">
          <div class="flex items-center gap-2">
            <span class={d.status === "pending" ? "text-warn" : "text-ok"}>{d.status === "pending" ? "⚑ pending" : "✓ decided"}</span>
            <span class="ml-auto text-muted">{d.id}</span>
          </div>
          <h3 class="mt-1 text-sm font-semibold">{d.title}</h3>
          <p class="mt-1 text-muted">{d.summary}</p>
        </article>
      {:else}
        <p class="text-xs text-muted">No Lawh decisions yet. orc publishes them here when a human must decide.</p>
      {/each}
    </Tabs.Content>

    <Tabs.Content value="browser" class="min-h-0 flex-1 p-3 text-xs text-muted">
      {#if daemon.state.preview}
        <p class="text-fg">Preview: <span class="font-mono">{daemon.state.preview.url}</span> ({daemon.state.preview.status})</p>
      {:else}
        <p>No app preview running.</p>
      {/if}
      <p class="mt-2">Embedded previews run in a separate unprivileged webview with no IPC/fs/shell access (D5-5).</p>
    </Tabs.Content>

    <Tabs.Content value="simulator" class="min-h-0 flex-1 p-3 text-xs text-muted">
      {#if daemon.state.simulator}
        <p class="text-fg">{daemon.state.simulator.name} · {daemon.state.simulator.platform} · {daemon.state.simulator.status}</p>
      {:else}
        <p>No simulator booted. Devices are discovered from installed Xcode / Android SDK tooling only (D5-5).</p>
      {/if}
    </Tabs.Content>

    <Tabs.Content value="diff" class="min-h-0 flex-1 p-3 text-xs text-muted">
      {#if daemon.activeProject?.pr}
        {@const pr = daemon.activeProject.pr}
        <p class="text-fg">PR #{pr.number} · {pr.state} · checks {pr.checks}</p>
      {:else}
        <p>No PR for this project yet.</p>
      {/if}
      <p class="mt-2">Turn-scoped diffs and the PR/CI inspector land in D5-4.</p>
    </Tabs.Content>
  </Tabs.Root>
</aside>
