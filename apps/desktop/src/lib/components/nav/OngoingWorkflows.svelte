<!--
  Ongoing workflows across every project (the requirements stage for now): the workflow's name,
  its project and thread, the stage, "Waiting for you" and how long it has run. A row opens the
  thread where the run is waiting. Hidden when nothing is ongoing.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import type { MessageKey } from "../../i18n/catalog.en";
  import { requirements, type RequirementsRun } from "../../requirements/requirements.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";

  let now = $state(Date.now());
  $effect(() => {
    const t = setInterval(() => (now = Date.now()), 30_000);
    return () => clearInterval(t);
  });

  const runs = $derived(requirements.runs.filter((r) => r.status === "active"));

  function projectName(run: RequirementsRun): string {
    return daemon.state.projects.find((p) => p.id === run.projectId)?.name ?? run.projectId;
  }

  function stage(run: RequirementsRun): string {
    if (run.waitingForYou) return i18n.t("requirements.waitingForYou");
    return i18n.t(`requirements.stage.${run.stage}` as MessageKey);
  }

  function age(run: RequirementsRun): string {
    const minutes = Math.floor(Math.max(0, now - run.startedAtMs) / 60_000);
    if (minutes < 1) return i18n.t("requirements.ageNow");
    const [value, unit] = minutes < 60 ? [minutes, "minute"] : minutes < 1440 ? [Math.floor(minutes / 60), "hour"] : [Math.floor(minutes / 1440), "day"];
    const time = new Intl.NumberFormat(i18n.locale, { style: "unit", unit, unitDisplay: "short" }).format(value);
    return i18n.t("requirements.ageAgo", { time });
  }

  function open(run: RequirementsRun): void {
    requirements.focusRun = run.runId;
    daemon.selectProject(run.projectId);
    ui.closeView();
  }
</script>

{#if runs.length}
  <section class="mt-4" aria-label={i18n.t("requirements.ongoingCount", { count: runs.length })} data-testid="nav-ongoing">
    <h2 class="eyebrow flex h-7 items-center gap-1.5 px-2">
      {i18n.t("requirements.ongoing")} <span class="text-dim tabular-nums">{runs.length}</span>
    </h2>
    <ul class="space-y-px">
      {#each runs as run (run.runId)}
        <li>
          <button
            type="button"
            class="nav-row !h-auto items-start py-1.5"
            aria-label={i18n.t("requirements.openLabel", { name: i18n.t("requirements.name"), project: projectName(run), stage: stage(run) })}
            onclick={() => open(run)}
            data-testid="nav-ongoing-row"
            data-run={run.runId}
          >
            <Icon name="tasks" size={15} class="mt-0.5 shrink-0" />
            <span class="min-w-0 flex-1 text-start">
              <span class="block truncate font-medium">{i18n.t("requirements.name")}</span>
              <span class="block truncate text-2xs text-faint">{projectName(run)}{run.title ? ` · ${run.title}` : ""}</span>
              <span class="flex items-center gap-1.5 text-2xs">
                <span class={run.waitingForYou ? "font-medium text-accent" : "text-muted"} data-testid="nav-ongoing-stage">{stage(run)}</span>
                <span class="text-faint tabular-nums">{age(run)}</span>
              </span>
            </span>
          </button>
        </li>
      {/each}
    </ul>
  </section>
{/if}
