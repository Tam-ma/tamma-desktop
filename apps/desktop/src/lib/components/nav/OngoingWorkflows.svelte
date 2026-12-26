<!--
  Ongoing workflows across every project (gathering requirements, debugging, and test-first
  coding): the workflow's name, its project and thread, the stage, "Waiting for you" and how long
  it has run. A row opens the thread where the run is waiting. Hidden when nothing is ongoing.
-->
<script lang="ts">
  import { guidanceFor } from "../../brain/tamma-ai";
  import { i18n } from "../../i18n/i18n.svelte";
  import type { MessageKey } from "../../i18n/catalog.en";
  import { requirements, type RequirementsRun } from "../../requirements/requirements.svelte";
  import { devruns, type DevRun } from "../../devruns/devruns.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import { ui } from "../../stores/ui.svelte";
  import Icon from "../primitives/Icon.svelte";

  let now = $state(Date.now());
  $effect(() => {
    const t = setInterval(() => (now = Date.now()), 30_000);
    return () => clearInterval(t);
  });

  /** One row: a requirements run or a debug or coding run. */
  interface Row {
    runId: string;
    projectId: string;
    name: string;
    title: string | null;
    stage: string;
    waitingForYou: boolean;
    startedAtMs: number;
    icon: "tasks" | "target" | "code";
    open: () => void;
  }

  function projectName(projectId: string): string {
    return daemon.state.projects.find((p) => p.id === projectId)?.name ?? projectId;
  }

  function requirementsRow(run: RequirementsRun): Row {
    const needsUpdate = guidanceFor(run.lastErrorCode) === "updateRequired";
    return {
      runId: run.runId,
      projectId: run.projectId,
      name: i18n.t("requirements.name"),
      title: run.title,
      stage: needsUpdate
        ? i18n.t("devruns.work.updateRequired")
        : run.waitingForYou
          ? i18n.t("requirements.waitingForYou")
          : i18n.t(`requirements.stage.${run.stage}` as MessageKey),
      waitingForYou: run.waitingForYou || needsUpdate,
      startedAtMs: run.startedAtMs,
      icon: "tasks",
      open: () => {
        requirements.focusRun = run.runId;
        go(run.projectId);
      },
    };
  }

  function devRow(run: DevRun): Row {
    const needsUpdate = guidanceFor(run.lastErrorCode) === "updateRequired";
    return {
      runId: run.runId,
      projectId: run.projectId,
      name: i18n.t(run.kind === "debug" ? "devruns.name.debug" : "devruns.name.coding"),
      title: run.title,
      stage: needsUpdate
        ? i18n.t("devruns.work.updateRequired")
        : run.waitingForYou
          ? i18n.t("requirements.waitingForYou")
          : i18n.t(`devruns.stage.${run.kind}.${run.stage}` as MessageKey),
      waitingForYou: run.waitingForYou || needsUpdate,
      startedAtMs: run.startedAtMs,
      icon: run.kind === "debug" ? "target" : "code",
      open: () => {
        devruns.focusRun = run.runId;
        go(run.projectId);
      },
    };
  }

  const runs = $derived<Row[]>(
    [...requirements.runs.filter((r) => r.status === "active").map(requirementsRow), ...devruns.ongoing().map(devRow)].sort((a, b) => a.startedAtMs - b.startedAtMs),
  );

  function age(row: Row): string {
    const minutes = Math.floor(Math.max(0, now - row.startedAtMs) / 60_000);
    if (minutes < 1) return i18n.t("requirements.ageNow");
    const [value, unit] = minutes < 60 ? [minutes, "minute"] : minutes < 1440 ? [Math.floor(minutes / 60), "hour"] : [Math.floor(minutes / 1440), "day"];
    const time = new Intl.NumberFormat(i18n.locale, { style: "unit", unit, unitDisplay: "short" }).format(value);
    return i18n.t("requirements.ageAgo", { time });
  }

  function go(projectId: string): void {
    daemon.selectProject(projectId);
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
            aria-label={run.title
              ? i18n.t("requirements.openLabelTitled", { name: run.name, title: run.title, project: projectName(run.projectId), stage: run.stage })
              : i18n.t("requirements.openLabel", { name: run.name, project: projectName(run.projectId), stage: run.stage })}
            onclick={() => run.open()}
            data-testid="nav-ongoing-row"
            data-run={run.runId}
          >
            <Icon name={run.icon} size={15} class="mt-0.5 shrink-0" />
            <span class="min-w-0 flex-1 text-start">
              <span class="block truncate font-medium">{run.name}</span>
              <span class="block truncate text-2xs text-faint">{projectName(run.projectId)}{run.title ? ` · ${run.title}` : ""}</span>
              <span class="flex items-center gap-1.5 text-2xs">
                <span class={run.waitingForYou ? "font-medium text-accent" : "text-muted"} data-testid="nav-ongoing-stage">{run.stage}</span>
                <span class="text-faint tabular-nums">{age(run)}</span>
              </span>
            </span>
          </button>
        </li>
      {/each}
    </ul>
  </section>
{/if}
