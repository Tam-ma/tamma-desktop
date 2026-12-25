<!--
  "How the time went" on the run's completion card: where the run's wall time
  went, per phase and step (agent working, tools, waiting on the person,
  repairs and retries, Tamma's own steps, and any unexplained time), the
  delays with their causes, each turn's agent, account and models, and who
  answered each question, card and gate. Shown lengths are rounded so each
  row adds up to its total. Read
  from `workflow.timing` the first time it is opened. Numbers, ids, models
  and causes stay left-to-right inside the Arabic view.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { daemon } from "../../stores/daemon.svelte";
  import {
    BUCKETS,
    answeredByLabel,
    mutationPointLabel,
    bucketCells,
    delayLabel,
    fmtClock,
    fmtDuration,
    fmtTokenCount,
    noteLabel,
    parseRunTiming,
    type RunTiming,
  } from "../../usage/run-timing";

  let { runId }: { runId: string } = $props();

  let timing = $state<RunTiming | null>(null);
  let failed = $state(false);
  let loading = $state(false);
  let loadedFor = "";

  const t = (key: Parameters<typeof i18n.t>[0], params?: Record<string, string | number>) => i18n.t(key, params);

  async function load(): Promise<void> {
    const id = runId;
    if (loading || loadedFor === id) return;
    loading = true;
    failed = false;
    try {
      const raw = await daemon.call({ op: "workflow_timing", workflow_id: id });
      if (id === runId) {
        timing = parseRunTiming(raw);
        loadedFor = id;
      }
    } catch {
      if (id === runId) failed = true;
    } finally {
      loading = false;
    }
  }

  function onToggle(event: Event): void {
    if ((event.currentTarget as HTMLDetailsElement).open) void load();
  }

  const place = (phase: string, step: string | null) => (step ? `${phase}/${step}` : phase);
</script>

<details class="text-xs" data-testid="run-timing" ontoggle={onToggle}>
  <summary class="cursor-pointer text-muted">{t("runTiming.open")}</summary>
  {#if loading && !timing}
    <p class="mt-1 text-2xs text-faint">{t("runTiming.loading")}</p>
  {:else if failed}
    <p class="mt-1 text-2xs text-faint" data-testid="run-timing-failed">{t("runTiming.failed")}</p>
  {:else if timing}
    {@const run = timing}
    {@const cells = bucketCells(run.buckets, run.wallMs)}
    <div class="mt-2 flex flex-col gap-3">
      <table class="w-full max-w-md" data-testid="run-timing-buckets">
        <caption class="text-start font-medium">
          {t("runTiming.total")} <span dir="ltr" class="tabular-nums">{fmtDuration(run.wallMs)}</span>
          · <span dir="ltr" class="tabular-nums">{fmtClock(run.startedAtMs)} → {fmtClock(run.endedAtMs)} UTC</span>
        </caption>
        <tbody>
          {#each BUCKETS as bucket (bucket.key)}
            <tr data-bucket={bucket.key}>
              <th scope="row" class="text-start font-normal">{t(bucket.label)}</th>
              {#if bucket.key === "toolsMs" && !run.toolsSeparable}
                <td colspan="2" class="text-faint">{t("runTiming.toolsInAgent")}</td>
              {:else}
                <td dir="ltr" class="text-end tabular-nums">{cells[bucket.key].time}</td>
                <td dir="ltr" class="text-end tabular-nums text-faint">{cells[bucket.key].share}</td>
              {/if}
            </tr>
            {#if bucket.key === "personMs"}
              <tr class="text-faint">
                <th scope="row" class="ps-3 text-start font-normal">{t("runTiming.toolApprovals", { count: run.person.toolApprovals })}</th>
                <td dir="ltr" class="text-end tabular-nums">{fmtDuration(run.person.toolApprovalMs)}</td>
                <td></td>
              </tr>
              <tr class="text-faint">
                <th scope="row" class="ps-3 text-start font-normal">{t("runTiming.cards", { count: run.person.cards })}</th>
                <td dir="ltr" class="text-end tabular-nums">{fmtDuration(run.person.cardMs)}</td>
                <td></td>
              </tr>
              {#if run.person.replies > 0}
                <tr class="text-faint" data-testid="run-timing-replies">
                  <th scope="row" class="ps-3 text-start font-normal">{t("runTiming.replies", { count: run.person.replies })}</th>
                  <td dir="ltr" class="text-end tabular-nums">{fmtDuration(run.person.replyMs)}</td>
                  <td></td>
                </tr>
              {/if}
              {#if run.person.pauses > 0}
                <tr class="text-faint">
                  <th scope="row" class="ps-3 text-start font-normal">{t("runTiming.pauses", { count: run.person.pauses })}</th>
                  <td dir="ltr" class="text-end tabular-nums">{fmtDuration(run.person.pauseMs)}</td>
                  <td></td>
                </tr>
              {/if}
              <tr class="text-2xs text-faint" data-testid="run-timing-person-overlap">
                <td colspan="3" class="ps-3">{t("runTiming.personOverlap")}</td>
              </tr>
            {/if}
          {/each}
        </tbody>
      </table>

      <div class="overflow-x-auto">
        <table class="min-w-full" data-testid="run-timing-phases">
          <caption class="text-start font-medium">{t("runTiming.phases")}</caption>
          <thead class="text-faint">
            <tr>
              <th scope="col" class="text-start font-normal">{t("runTiming.col.phase")}</th>
              <th scope="col" class="text-end font-normal">{t("runTiming.col.start")}</th>
              <th scope="col" class="text-end font-normal">{t("runTiming.col.wall")}</th>
              {#each BUCKETS as bucket (bucket.key)}
                <th scope="col" class="text-end font-normal">{t(bucket.label)}</th>
              {/each}
              <th scope="col" class="text-end font-normal">{t("runTiming.col.turns")}</th>
              <th scope="col" class="text-start font-normal">{t("runTiming.col.agent")}</th>
            </tr>
          </thead>
          <tbody>
            {#each run.phases as phase (phase.id + phase.startedAtMs)}
              {@const phaseCells = bucketCells(phase.buckets, phase.wallMs)}
              <tr data-phase={phase.id}>
                <th scope="row" class="text-start font-normal"><bdi dir="ltr" class="font-mono">{phase.id}</bdi></th>
                <td dir="ltr" class="text-end tabular-nums">{fmtClock(phase.startedAtMs)}</td>
                <td dir="ltr" class="text-end tabular-nums">{fmtDuration(phase.wallMs)}</td>
                {#each BUCKETS as bucket (bucket.key)}
                  <td dir="ltr" class="text-end tabular-nums">{phaseCells[bucket.key].time}</td>
                {/each}
                <td class="text-end">
                  {#if phase.turns === 0}
                    <span class="text-faint">{t("runTiming.noModel")}</span>
                  {:else}
                    <span dir="ltr" class="tabular-nums">{phase.turns}</span>
                  {/if}
                </td>
                <td class="text-start">
                  {#if phase.agent}<bdi dir="ltr" class="font-mono">{phase.agent}</bdi>{#if phase.title} · {phase.title}{/if}{:else if phase.actor}<bdi dir="ltr" class="font-mono">{phase.actor}</bdi>{/if}
                  {#if phase.autoAllowed > 0}
                    <span class="text-faint" data-testid="run-timing-auto-allowed">· {t("runTiming.autoAllowed", { count: phase.autoAllowed })}</span>
                  {/if}
                </td>
              </tr>
              {#each phase.steps as step, i (step.id + i)}
                {@const stepCells = bucketCells(step.buckets, step.wallMs)}
                <tr class="text-muted" data-step={step.id}>
                  <th scope="row" class="ps-3 text-start font-normal"><bdi dir="ltr" class="font-mono">{step.id}</bdi></th>
                  <td dir="ltr" class="text-end tabular-nums">{fmtClock(step.startedAtMs)}</td>
                  <td dir="ltr" class="text-end tabular-nums">{fmtDuration(step.wallMs)}</td>
                  {#each BUCKETS as bucket (bucket.key)}
                    <td dir="ltr" class="text-end tabular-nums">{stepCells[bucket.key].time}</td>
                  {/each}
                  <td></td>
                  <td></td>
                </tr>
              {/each}
            {/each}
          </tbody>
        </table>
      </div>

      {#if run.delays.length > 0}
        <div class="overflow-x-auto">
          <table class="min-w-full" data-testid="run-timing-delays">
            <caption class="text-start font-medium">{t("runTiming.delays")}</caption>
            <thead class="text-faint">
              <tr>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.start")}</th>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.phase")}</th>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.kind")}</th>
                <th scope="col" class="text-end font-normal">{t("runTiming.col.length")}</th>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.by")}</th>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.cause")}</th>
              </tr>
            </thead>
            <tbody>
              {#each run.delays as delay, i (i)}
                <tr data-delay={delay.kind}>
                  <td dir="ltr" class="tabular-nums">{fmtClock(delay.startedAtMs)}</td>
                  <td><bdi dir="ltr" class="font-mono">{place(delay.phase, delay.step)}</bdi></td>
                  <td>{delayLabel(delay.kind, t)}</td>
                  <td dir="ltr" class="text-end tabular-nums">{fmtDuration(delay.ms)}</td>
                  <td>{delay.answeredBy ? answeredByLabel(delay.answeredBy, t) : "–"}</td>
                  <td><bdi dir="ltr" class="font-mono">{delay.cause}</bdi></td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}

      {#if run.turns.length > 0}
        <div class="overflow-x-auto">
          <table class="min-w-full" data-testid="run-timing-turns">
            <caption class="text-start font-medium">{t("runTiming.turns")}</caption>
            <thead class="text-faint">
              <tr>
                <th scope="col" class="text-end font-normal">#</th>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.phase")}</th>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.agent")}</th>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.role")}</th>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.account")}</th>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.cli")}</th>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.requested")}</th>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.actual")}</th>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.session")}</th>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.fallback")}</th>
                <th scope="col" class="text-end font-normal">{t("runTiming.col.tokens")}</th>
                <th scope="col" class="text-end font-normal">{t("runTiming.col.cost")}</th>
                <th scope="col" class="text-end font-normal">{t("runTiming.col.length")}</th>
              </tr>
            </thead>
            <tbody>
              {#each run.turns as turn (turn.index)}
                <tr data-turn={turn.index} data-repair={turn.repair ? "yes" : undefined}>
                  <td dir="ltr" class="text-end tabular-nums">{turn.index}</td>
                  <td><bdi dir="ltr" class="font-mono">{place(turn.phase, turn.step)}</bdi></td>
                  <td>
                    {#if turn.agent}<bdi dir="ltr" class="font-mono">{turn.agent}</bdi>{/if}{#if turn.subThread} · {turn.subThread}{/if}
                  </td>
                  <td>
                    <bdi dir="ltr" class="font-mono">{turn.role ?? "–"}{turn.workRole && turn.workRole !== turn.role ? `/${turn.workRole}` : ""}{turn.brainRole && turn.brainRole !== turn.role ? ` (${turn.brainRole})` : turn.routingRole ? ` via ${turn.routingRole}` : ""}</bdi>
                    {#if turn.roleFlag}
                      <span class="text-warn" data-testid="run-timing-role-flag" title={turn.roleFlag}>
                        {t(turn.roleFlag === "routing_role" ? "runTiming.roleRouting" : "runTiming.roleContradicts", { role: turn.inputsRole ?? "–" })}
                      </span>
                    {/if}
                  </td>
                  <td><bdi dir="ltr" class="font-mono">{turn.account ?? "–"} · {turn.provider ?? "–"}</bdi></td>
                  <td data-testid="run-timing-cli" title={turn.cli?.path ?? undefined}>
                    {#if turn.cli?.kind === "none"}{t("runTiming.cliNone")}
                    {:else if turn.cli?.kind === "bundled"}<bdi dir="ltr" class="font-mono">claude</bdi> {t("runTiming.cliBundled")}
                    {:else if turn.cli?.name}<bdi dir="ltr" class="font-mono">{turn.cli.name}</bdi>
                      {#if turn.cli.version && turn.cli.version !== "unknown"}<bdi dir="ltr" class="font-mono">{turn.cli.version}</bdi>{:else}<span class="text-warn">{t("runTiming.cliUnknown")}</span>{/if}
                    {:else}<span class="text-warn">{t("runTiming.cliUnknown")}</span>{/if}
                  </td>
                  <td data-testid="run-timing-requested">{#if turn.requestedModel}<bdi dir="ltr" class="font-mono">{turn.requestedModel}</bdi>{:else}–{/if}</td>
                  <td data-testid="run-timing-actual" title={turn.modelSource ?? undefined}>
                    {#if turn.actualModel}<bdi dir="ltr" class="font-mono">{turn.actualModel}</bdi>{:else}<span class="text-warn">{t("runTiming.modelUnknown")}</span>{/if}
                  </td>
                  <td>{turn.resumed === null ? "?" : t(turn.resumed ? "runTiming.resumed" : "runTiming.newSession")}</td>
                  <td>
                    {#if turn.fellBack}
                      {t("runTiming.fellBack")} {#if turn.fallbackReason === "own_tool_settings"}{t("runTiming.ownToolSettings")}{:else}<bdi dir="ltr" class="font-mono">{turn.fallbackReason ?? ""}</bdi>{/if}
                    {:else if turn.fellBack === false}
                      {t("runTiming.noFallback")}
                    {:else}
                      ?
                    {/if}
                  </td>
                  <td dir="ltr" class="text-end tabular-nums" title={t("runTiming.tokenKinds")}>
                    {fmtTokenCount(turn.tokens.input)} / {fmtTokenCount(turn.tokens.cacheRead)} / {fmtTokenCount(turn.tokens.cacheWrite)} / {fmtTokenCount(turn.tokens.output)}
                  </td>
                  <td dir="ltr" class="text-end tabular-nums">{turn.costUsd ? `$${turn.costUsd}` : "–"}</td>
                  <td dir="ltr" class="text-end tabular-nums">{fmtDuration(turn.ms)}</td>
                </tr>
                {#if turn.repair}
                  <tr class="text-faint">
                    <td></td>
                    <td colspan="11">{t("runTiming.repairOf")} <bdi dir="ltr" class="font-mono">{turn.repair}</bdi></td>
                  </tr>
                {/if}
              {/each}
            </tbody>
          </table>
        </div>
      {/if}

      {#if run.answers.length > 0}
        <div class="overflow-x-auto">
          <table class="min-w-full" data-testid="run-timing-answers">
            <caption class="text-start font-medium">{t("runTiming.answers")}</caption>
            <thead class="text-faint">
              <tr>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.asked")}</th>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.phase")}</th>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.kind")}</th>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.by")}</th>
                <th scope="col" class="text-end font-normal">{t("runTiming.col.wait")}</th>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.subject")}</th>
              </tr>
            </thead>
            <tbody>
              {#each run.answers as answer, i (i)}
                <tr data-answer={answer.answeredBy}>
                  <td dir="ltr" class="tabular-nums">{fmtClock(answer.askedAtMs)}</td>
                  <td><bdi dir="ltr" class="font-mono">{answer.phase}</bdi></td>
                  <td>{delayLabel(answer.kind, t)}</td>
                  <td>{answeredByLabel(answer.answeredBy, t)}</td>
                  <td dir="ltr" class="text-end tabular-nums">{fmtDuration(answer.waitMs)}</td>
                  <td><bdi dir="ltr" class="font-mono">{answer.subject}</bdi></td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}

      {#if run.mutations.length > 0}
        <div class="overflow-x-auto">
          <table class="min-w-full" data-testid="run-timing-mutations">
            <caption class="text-start font-medium">{t("runTiming.mutations")}</caption>
            <thead class="text-faint">
              <tr>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.checked")}</th>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.origin")}</th>
                <th scope="col" class="text-end font-normal">{t("runTiming.col.place")}</th>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.point")}</th>
                <th scope="col" class="text-start font-normal">{t("runTiming.col.caught")}</th>
                <th scope="col" class="text-end font-normal">{t("runTiming.col.failed")}</th>
                <th scope="col" class="text-end font-normal">{t("runTiming.col.length")}</th>
              </tr>
            </thead>
            <tbody>
              {#each run.mutations as mutation, i (i)}
                <tr data-caught={mutation.caught}>
                  <td dir="ltr" class="tabular-nums">{fmtClock(mutation.recordedAtMs)}</td>
                  <td><bdi dir="ltr" class="font-mono">{mutation.origin}</bdi></td>
                  <td dir="ltr" class="text-end tabular-nums">{mutation.occurrence}</td>
                  <td>{mutationPointLabel(mutation.point, t)}</td>
                  <td>{mutation.caught ? t("runTiming.caught") : t("runTiming.uncaught")}</td>
                  <td dir="ltr" class="text-end tabular-nums">{mutation.failedTests}</td>
                  <td dir="ltr" class="text-end tabular-nums">{fmtDuration(mutation.ms)}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}

      {#if run.notes.length > 0}
        <ul class="text-2xs text-faint" data-testid="run-timing-notes">
          {#each run.notes as note (note.code)}
            <li data-note={note.code}>{noteLabel(note, t)}</li>
          {/each}
        </ul>
      {/if}
    </div>
  {/if}
</details>
