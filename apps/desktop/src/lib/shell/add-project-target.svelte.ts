/**
 * The computer Add project works on. Every option (local folder, new project, clone from a
 * connected host, Git URL) runs its steps through one `AddProjectTarget`: browsing for a
 * folder, the projects root, previews, making a new project's (plain, Git-free) folder, the
 * clone, the final registration (`addProjectFromPath`, the same checks as a typed path), and
 * `git init` when the person asks for a Git repository.
 *
 * Today there is one target, this computer. A paired computer (multi-device sync, #284) can
 * later register its own target that runs the same steps on that machine, with that
 * machine's git credentials and connectors; the UI shows a computer selector only when more
 * than one target is registered.
 */
import { normalizeAccounts, normalizeResources } from "../connectors/model";
import { i18n } from "../i18n/i18n.svelte";
import type { ProjectsRoot, ProjectTarget } from "../ipc/types";
import { daemon } from "../stores/daemon.svelte";
import { ui } from "../stores/ui.svelte";
import { addPathResult, addProjectResult, type AddProjectResult } from "./add-project";

export interface CloneHost {
  accountId: string;
  kind: "github" | "gitlab";
  host: string;
  /** "GitHub · octocat" — shown in the host selector. */
  label: string;
}

/** One computer that Add project can make and register projects on. */
export interface AddProjectTarget {
  readonly id: string;
  /** Shown in the computer selector (only when there is more than one target). */
  label(): string;
  /** The folder dialog (or a dropped folder's token), then the same checks as a typed path. */
  pickFolder(dropToken?: string): Promise<AddProjectResult>;
  /** The last step of every option: registers an existing folder (`addProjectFromPath`). */
  addFolder(path: string): Promise<AddProjectResult>;
  projectsRoot(): Promise<ProjectsRoot>;
  /** Saves a typed root, or goes back to the default (`null`). */
  setProjectsRoot(path: string | null): Promise<ProjectsRoot>;
  /** Chooses the root in a folder dialog; `null` when cancelled. */
  pickProjectsRoot(): Promise<ProjectsRoot | null>;
  /** The folder New project would make, or the refusal. */
  previewNew(name: string): Promise<ProjectTarget>;
  /** The folder a clone of `url` would make, or the refusal. */
  previewClone(url: string): Promise<ProjectTarget>;
  /** Makes the plain empty folder `<root>/<name>` (no Git: Tamma never makes a repository on its own). */
  create(name: string): Promise<ProjectTarget>;
  /**
   * Makes registered project `projectId`'s own folder a Git repository (`git init` only), when
   * the person asked for one. Resolves to Git's identity warning, if any.
   */
  initGit(projectId: string): Promise<string | null>;
  /** Clones `url` into `<root>/<name>`; progress comes as `shell.clone_progress` for `requestId`. */
  clone(url: string, requestId: string): Promise<ProjectTarget>;
  cancelClone(requestId: string): Promise<boolean>;
  /** The GitHub and GitLab accounts connected on this target. */
  cloneHosts(): Promise<CloneHost[]>;
  /** An account's repositories (`owner/name`), most recently updated first. */
  hostRepos(accountId: string): Promise<string[]>;
}

const DEFAULT_HOSTS = { github: "github.com", gitlab: "gitlab.com" } as const;

export const THIS_COMPUTER = "this-computer";

/** This computer: the native host makes folders and runs git; the daemon registers them. */
export const thisComputer: AddProjectTarget = {
  id: THIS_COMPUTER,
  label: () => i18n.t("project.target.thisComputer"),
  pickFolder: (dropToken) => addProjectResult(dropToken),
  addFolder: (path) => addPathResult(path),
  projectsRoot: () => daemon.request("projects_root_get", {}),
  setProjectsRoot: (path) => daemon.request("projects_root_set", { path }),
  pickProjectsRoot: () => daemon.request("projects_root_pick", {}),
  previewNew: (name) => daemon.request("project_new_preview", { name }),
  previewClone: (url) => daemon.request("project_clone_preview", { url }),
  create: (name) => daemon.request("project_create", { name }),
  initGit: (projectId) => daemon.makeProjectGitRepo(projectId),
  clone: (url, requestId) => daemon.request("project_clone", { url, requestId }),
  cancelClone: (requestId) => daemon.request("project_clone_cancel", { requestId }),
  async cloneHosts() {
    const accounts = normalizeAccounts(await daemon.call({ op: "connector_account_list" }));
    return accounts.flatMap((a) => {
      if ((a.kind !== "github" && a.kind !== "gitlab") || a.status !== "active") return [];
      const host = (a.host || DEFAULT_HOSTS[a.kind]).toLowerCase();
      const site = a.kind === "github" ? "GitHub" : "GitLab";
      const where = host === DEFAULT_HOSTS[a.kind] ? site : `${site} (${host})`;
      return [{ accountId: a.id, kind: a.kind, host, label: a.login ? `${where} · ${a.login}` : where }];
    });
  },
  async hostRepos(accountId) {
    const resources = normalizeResources(await daemon.call({ op: "connector_account_resources", account_id: accountId }));
    return resources.flatMap((r) => (r.kind === "repo" && r.id.startsWith("repo:") ? [r.id.slice(5)] : []));
  },
};

class AddProjectTargets {
  list = $state.raw<readonly AddProjectTarget[]>([thisComputer]);

  /** Adds a target (a paired computer, later); returns its removal. This computer stays first. */
  register(target: AddProjectTarget): () => void {
    if (this.list.some((t) => t.id === target.id)) return () => {};
    this.list = [...this.list, target];
    let active = true;
    return () => {
      if (!active) return;
      active = false;
      if (target.id !== THIS_COMPUTER) this.list = this.list.filter((t) => t !== target);
    };
  }

  /** The target with `id`, or this computer. */
  get(id?: string | null): AddProjectTarget {
    return this.list.find((t) => t.id === id) ?? thisComputer;
  }
}

export const addProjectTargets = new AddProjectTargets();

/**
 * The File menu, the shortcut and a folder dropped on the window: the folder dialog (or the
 * dropped folder) on this computer, through its target.
 */
export async function addProjectFromWindow(dropToken?: string): Promise<void> {
  const { notice } = await thisComputer.pickFolder(dropToken);
  if (notice) ui.notice = notice;
}
