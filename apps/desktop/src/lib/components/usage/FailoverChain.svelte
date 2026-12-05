<!--
  Compatible Model Tiers failover chain, read from tammad's dry-run router
  (`provider.routing.simulate`): each position in order, why an entry is
  excluded and when it becomes eligible again, and which one would be chosen.
-->
<script lang="ts">
  import { normalizeSimulation, type RouteSimulation } from "../../config/layers";
  import { daemon } from "../../stores/daemon.svelte";
  import { formatCountdown } from "../../usage/limits";
  import { i18n } from "../../i18n/i18n.svelte";
  import Icon from "../primitives/Icon.svelte";

  let { now }: { now: number } = $props();
  const ROLES = ["coder", "reviewer", "planner"] as const;
  let role = $state<(typeof ROLES)[number]>("coder");
  let sim = $state<RouteSimulation | null>(null);
  let error = $state<string | null>(null);
  let requestSeq = 0;

  async function run(r: (typeof ROLES)[number]): Promise<void> {
    const seq = ++requestSeq;
    role = r;
    error = null;
    try {
      const next = normalizeSimulation(await daemon.request("daemon_call", { op: { op: "routing_simulate", role: r } }));
      if (seq !== requestSeq) return;
      sim = next;
    } catch (e) {
      if (seq !== requestSeq) return;
      sim = null;
      error = e instanceof Error ? e.message : String(e);
    }
  }
  $effect(() => {
    void run("coder");
    return () => {
      requestSeq += 1;
    };
  });
</script>

<section class="rounded-xl border border-line bg-surface-2 p-3.5" aria-label={i18n.t("switcher.accountOrder")} data-testid="failover-chain">
  <div class="mb-2 flex flex-wrap items-center gap-2">
    <h3 class="flex items-center gap-1.5 text-[13px] font-semibold"><Icon name="route" size={14} class="text-faint" />{i18n.t("switcher.accountOrder")}</h3>
    <span class="text-2xs text-faint">dry run · nothing is dispatched</span>
    <div class="seg ml-auto" role="radiogroup" aria-label="Role to route">
      {#each ROLES as r (r)}
        <button type="button" role="radio" aria-checked={role === r} onclick={() => void run(r)}>{r}</button>
      {/each}
    </div>
  </div>
  {#if error}
    <p class="text-xs text-warn" role="alert">Routing simulation unavailable: {error}</p>
  {:else if !sim}
    <p class="text-xs text-faint">Simulating…</p>
  {:else}
    <ol class="flex flex-col gap-1" data-testid="chain-steps">
      {#each sim.steps as st (`${st.position}:${st.account}:${st.model}`)}
        <li class="flex items-center gap-2 rounded-md px-2 py-1.5 text-xs {st.chosen ? 'bg-accent/12 ring-1 ring-accent/40' : ''}" data-testid="chain-step" data-chosen={st.chosen || undefined}>
          <span class="w-5 text-right font-mono text-2xs text-faint">{st.position}</span>
          <span class="min-w-0 flex-1 truncate"><span class="font-medium">{st.account}</span> <span class="font-mono text-2xs text-muted">{st.model}</span></span>
          {#if st.tier}<span class="chip !h-5 text-2xs">{st.tier}</span>{/if}
          {#if st.chosen}
            <span class="text-2xs font-semibold text-accent-2">selected</span>
          {:else if st.exhausted}
            <span class="max-w-[45%] truncate text-2xs text-warn" data-testid="chain-step-exhausted">out of usage{st.exhaustedUntil ? ` until ${new Date(st.exhaustedUntil).toLocaleString([], { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" })}` : ""}</span>
          {:else if !st.eligible}
            <span class="max-w-[45%] truncate text-2xs text-faint" title={st.reasons.join(", ")}>{st.reasons.join(", ") || "excluded"}{st.nextEligibleAt ? ` · back in ${formatCountdown(st.nextEligibleAt - now)}` : ""}</span>
          {:else}
            <span class="text-2xs text-ok">eligible</span>
          {/if}
        </li>
      {/each}
    </ol>
    <p class="mt-2 text-2xs text-faint" data-testid="chain-status">
      {sim.fallback ? `${sim.fallback.insteadOf} is out of usage — would continue on ${sim.fallback.account}.` : sim.status === "switched" ? "First choice unavailable — would continue on the next account." : sim.status === "suspended" ? `Paused: ${sim.suspension ?? "no account is available"}` : "First choice selected."}
    </p>
  {/if}
</section>
