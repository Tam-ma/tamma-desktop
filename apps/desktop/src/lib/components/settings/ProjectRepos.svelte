<!--
  A project's repositories: what the shared flow `project.repos.discover` recorded, with
  "Scan again", "Remove" and "Add" by path. Folders come from the local-only
  `project_repos_list` op and are shown only here, on this computer.
-->
<script lang="ts">
  import { i18n } from "../../i18n/i18n.svelte";
  import { arr, obj, s } from "../../ipc/daemon-ops";
  import { FLOW_TRIGGER } from "../../ipc/flow-triggers";
  import { daemon } from "../../stores/daemon.svelte";
  import { repoDiscoveryPending, repoSearchEnd, type RepoSearchOff } from "../../stores/reducer";
  import { plainText } from "../../text-entry";

  let { projectId }: { projectId: string } = $props();

  /** What the daemon records for a repository (the table's CHECK list). */
  type RepoState = "active" | "excluded" | "missing";
  type Repo = { name: string; path: string; branch: string; remote: boolean; state: RepoState };

  // Every state has its words: adding a state to the union fails the type check here.
  const STATUS: Record<RepoState, "repos.present" | "repos.removed" | "repos.missing"> = {
    active: "repos.present",
    excluded: "repos.removed",
    missing: "repos.missing",
  };

  // Every reason a search is off has its words.
  const OFF: Record<RepoSearchOff, "" | "repos.scanOff" | "repos.scanDisabled" | "repos.scanTurnedOff" | "repos.scanTooDeep"> = {
    "": "",
    unavailable: "repos.scanOff",
    disabled: "repos.scanDisabled",
    turned_off: "repos.scanTurnedOff",
    too_deep: "repos.scanTooDeep",
  };

  /** A state this panel does not know is shown as missing: nothing is offered for it. */
  function stateOf(raw: string): RepoState {
    return raw === "active" || raw === "excluded" ? raw : "missing";
  }
  let repos = $state<Repo[]>([]);
  let loaded = $state(false);
  let busy = $state(false);
  let limited = $state(false);
  /** Why this computer cannot search, from opening a project or "Scan again": it is said in
   *  place of "No repositories found", since nothing was looked for. */
  const scanOff = $derived(OFF[daemon.state.repoSearchOff]);
  /** A search kept until it arrives: it starts by itself then, unless cancelled here. */
  const held = $derived((daemon.state.repoSearchHeld[projectId] ?? []).length > 0);
  /** A search that is still going or waits on the person: never shown as nothing. It follows
   *  the run's events, so it clears when the run ends, and the list is read again then. */
  const run = $derived(repoDiscoveryPending(daemon.state, projectId));
  const pending = $derived(run === "waiting" ? "repos.waiting" : run === "running" ? "repos.running" : "");
  /** What an empty list means: nothing there, or nothing looked through yet. */
  const EMPTY = { "": "repos.notSearched", done: "repos.none", failed: "repos.searchFailed" } as const;
  const empty = $derived(EMPTY[repoSearchEnd(daemon.state, projectId)]);
  let pendingFor = "";
  let error = $state("");
  let unavailable = $state(false);
  let adding = $state("");

  const ERRORS: Record<string, "repos.outside" | "repos.notRepo"> = {
    "PROJECT.REPO_OUTSIDE": "repos.outside",
    "PROJECT.NOT_REPO_ROOT": "repos.notRepo",
  };

  function message(e: unknown): string {
    const code = e && typeof e === "object" && "code" in e ? String(e.code) : "";
    const key = ERRORS[code];
    if (key) return i18n.t(key);
    return e instanceof Error ? e.message : String(e);
  }

  function apply(raw: unknown, forId: string) {
    // An answer for another project (the view moved on) is dropped.
    if (forId !== projectId) return;
    repos = arr(obj(raw)["repos"]).map((r) => {
      const o = obj(r);
      return {
        name: s(o["name"]),
        path: s(o["path"]),
        branch: s(o["default_branch"]),
        remote: s(o["remote_url"]) !== "",
        state: stateOf(s(o["state"])),
      };
    });
    loaded = true;
  }

  async function load(id: string) {
    try {
      apply(await daemon.call({ op: "project_repos_list", project_id: id }), id);
      if (id === projectId) unavailable = false;
    } catch {
      // A failed read is a fixed line, not the raw reply: it must not repeat another row's error.
      if (id === projectId) unavailable = true;
    }
  }

  $effect(() => {
    const id = projectId;
    repos = [];
    loaded = false;
    limited = false;
    unavailable = false;
    error = "";
    void load(id);
  });

  $effect(() => {
    const id = projectId;
    const going = run !== "";
    if (!going && pendingFor === id) void load(id);
    pendingFor = going ? id : "";
  });

  async function scan() {
    const id = projectId;
    error = "";
    busy = true;
    try {
      const out = await daemon.searchRepositories(id, FLOW_TRIGGER.personRequest);
      const find = Object.values(obj(out?.["steps"])).map(obj).find((o) => "limited" in o);
      limited = !!find && find["limited"] !== null && find["limited"] !== undefined;
      await load(id);
    } catch (e) {
      error = message(e);
    } finally {
      busy = false;
    }
  }

  async function cancelHeld() {
    error = "";
    try {
      await daemon.cancelHeldSearch(projectId);
    } catch (e) { error = message(e); }
  }

  async function remove(name: string) {
    const id = projectId;
    error = "";
    try {
      await daemon.call({ op: "project_repos_remove", project_id: id, name });
      await load(id);
    } catch (e) { error = message(e); }
  }

  async function add() {
    const id = projectId;
    const path = adding.trim();
    if (!path) return;
    error = "";
    try {
      await daemon.call({ op: "project_repos_add", project_id: id, path });
      adding = "";
      await load(id);
    } catch (e) { error = message(e); }
  }
</script>

<div class="mt-2 flex flex-col gap-2 rounded-lg border border-line bg-surface-2 px-3 py-2 text-xs" data-testid="project-repos-{projectId}">
  <div class="flex items-center gap-2">
    <span class="font-medium">{i18n.t("repos.title")}</span>
    <span class="flex-1"></span>
    <button type="button" class="text-xs" disabled={!daemon.isLive || busy} onclick={() => void scan()} data-testid="project-repos-scan">{i18n.t(busy ? "repos.scanning" : "repos.scan")}</button>
  </div>
  {#if error}<p role="alert" class="text-danger">{error}</p>{/if}
  {#if limited}<p class="text-warn" data-testid="project-repos-limited">{i18n.t("repos.limited")}</p>{/if}
  {#if scanOff}<p class="text-muted" role="status" data-testid="project-repos-scan-off">{i18n.t(scanOff)}</p>{/if}
  {#if held}
    <p class="flex items-center gap-2 text-muted" role="status" data-testid="project-repos-held">
      <span class="flex-1">{i18n.t("repos.scanHeld")}</span>
      <button type="button" class="text-xs" disabled={!daemon.isLive} onclick={() => void cancelHeld()} data-testid="project-repos-held-cancel">{i18n.t("repos.scanHeldCancel")}</button>
    </p>
  {/if}
  {#if pending}<p class="text-warn" role="status" data-testid="project-repos-pending">{i18n.t(pending)}</p>{/if}
  {#if unavailable}<p class="text-muted" data-testid="project-repos-unavailable">{i18n.t("repos.unavailable")}</p>
  {:else if !loaded}<p class="text-muted">{i18n.t("repos.loading")}</p>
  {:else if !repos.length}
    {#if !scanOff && !pending && !held}<p class="text-muted" data-testid="project-repos-empty">{i18n.t(empty)}</p>{/if}
  {:else}
    <ul class="flex flex-col gap-1">
      {#each repos as repo (repo.name)}
        <li class="flex items-center gap-2" data-testid="project-repo" data-state={repo.state}>
          <span class="font-medium">{repo.name}</span>
          <span class="min-w-0 flex-1 truncate text-muted" title={repo.path}>{repo.path}</span>
          {#if repo.branch}<span class="chip !h-5 text-2xs">{repo.branch}</span>{/if}
          <span class="text-faint">{i18n.t(repo.remote ? "repos.hasRemote" : "repos.localOnly")}</span>
          <span class={repo.state === "active" ? "text-faint" : "text-warn"} data-testid="project-repo-status">{i18n.t(STATUS[repo.state])}</span>
          {#if repo.state === "active"}<button type="button" class="text-xs" disabled={!daemon.isLive} onclick={() => void remove(repo.name)} data-testid="project-repo-remove-{repo.name}">{i18n.t("repos.remove")}</button>{/if}
        </li>
      {/each}
    </ul>
  {/if}
  <form class="flex items-center gap-2" onsubmit={(e) => { e.preventDefault(); void add(); }}>
    <input {...plainText} autocomplete="off" class="min-w-0 flex-1" bind:value={adding} placeholder={i18n.t("repos.addPlaceholder")} aria-label={i18n.t("repos.addPlaceholder")} data-testid="project-repos-add-path" />
    <button type="submit" class="text-xs" disabled={!daemon.isLive || !adding.trim()} data-testid="project-repos-add">{i18n.t("repos.add")}</button>
  </form>
</div>
