/**
 * Add project's options: New project, From GitHub or GitLab, Git URL and Start without a
 * project. The native host makes the folder; each option then adds it with the same
 * `project_add` a typed path uses.
 */
import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { handleEffect } from "../../app-effects";
import { ar } from "../../i18n/catalog.ar";
import { en } from "../../i18n/catalog.en";
import { i18n } from "../../i18n/i18n.svelte";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { TransportError } from "../../ipc/transport";
import type { CommandName } from "../../ipc/types";
import {
  checkGitUrl, cloneProgress, filterRepos, projectNameError, repoCloneUrl,
} from "../../shell/new-project.svelte";
import { addProjectTargets, THIS_COMPUTER, type AddProjectTarget } from "../../shell/add-project-target.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { applyBatch, initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import { auditControls } from "../../../test/a11y";
import ProjectsRootSetting from "../settings/ProjectsRootSetting.svelte";
import AddProjectPrompt from "../shell/AddProjectPrompt.svelte";

const ROOT = "/home/dev/Projects";

function resetDaemon(live = true): void {
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = live ? "connected" : "idle";
  daemon.state.live = live
    ? { state: "connected", daemon: null, reason: null }
    : { state: "disconnected", daemon: null, reason: "offline" };
}

/** Folders that already exist under the root. */
let existing: Set<string>;
/** Resolves a running clone (tests control when git "finishes"). */
let finishClone: ((outcome: "ok" | "cancelled") => void) | null;

const NAME_ERRORS: [RegExp, string][] = [[/[/\\]/, "PROJECT.NAME_SEPARATOR"], [/\.\./, "PROJECT.NAME_DOTS"], [/^con$/i, "PROJECT.NAME_RESERVED"]];

function fakeHost() {
  const request = vi.spyOn(daemon, "request").mockImplementation((async (command: CommandName, args: Record<string, unknown>) => {
    switch (command) {
      case "projects_root_get":
        return { path: ROOT, isDefault: true };
      case "project_new_preview":
      case "project_create": {
        const name = String(args["name"]).trim();
        const bad = NAME_ERRORS.find(([re]) => re.test(name));
        if (bad) throw new TransportError(bad[1], "refused");
        if (existing.has(name)) throw new TransportError("PROJECT.EXISTS", "exists");
        if (command === "project_create") existing.add(name);
        return { path: `${ROOT}/${name}` };
      }
      case "project_clone_preview":
      case "project_clone": {
        const url = String(args["url"]);
        if (url.startsWith("file:")) throw new TransportError("PROJECT.URL_TRANSPORT", "refused");
        const name = url.replace(/\.git$/, "").split("/").pop() ?? "";
        if (existing.has(name)) throw new TransportError("PROJECT.EXISTS", "exists");
        if (command === "project_clone_preview") return { path: `${ROOT}/${name}` };
        const outcome = await new Promise<"ok" | "cancelled">((resolve) => (finishClone = resolve));
        if (outcome === "cancelled") throw new TransportError("GIT.CLONE_CANCELLED", "cancelled");
        existing.add(name);
        return { path: `${ROOT}/${name}` };
      }
      case "project_clone_cancel":
        finishClone?.("cancelled");
        return true;
      default:
        throw new Error(`unexpected ${command}`);
    }
  }) as never);
  const call = vi.spyOn(daemon, "call").mockImplementation(async (op: DaemonOp) => {
    switch (op.op) {
      case "project_add": {
        const path = op.path ?? "";
        const name = path.split("/").pop() ?? path;
        return { project_id: `p-${name}`, name, path };
      }
      case "connector_account_list":
        return { accounts: [
          { account_id: "gh1", kind: "github", host: "github.com", principal: { login: "octo" }, status: "active" },
          { account_id: "gl1", kind: "gitlab", host: "gitlab.example.com", principal: { login: "dev" }, status: "active" },
          { account_id: "lin", kind: "linear", host: "", principal: { login: "x" }, status: "active" },
        ] };
      case "connector_account_resources":
        return op.account_id === "gh1"
          ? { resources: [{ id: "repo:octo/shop", label: "octo/shop", kind: "repo" }, { id: "repo:octo/blog", label: "octo/blog", kind: "repo" }, { id: "github_project:P1", label: "Board", kind: "github_project" }] }
          : { resources: [{ id: "repo:team/api", label: "team/api", kind: "repo" }] };
      default:
        return {};
    }
  });
  return { request, call };
}

const tab = (o: string) => screen.getByTestId(`add-project-tab-${o}`);

describe("Add project options", () => {
  beforeEach(() => {
    resetDaemon(true);
    i18n.setLocale("en");
    existing = new Set(["taken"]);
    finishClone = null;
  });
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    i18n.setLocale("en");
    i18n.setExperimental([]);
    resetDaemon(false);
  });

  it("offers every option, with Local folder first", () => {
    fakeHost();
    render(AddProjectPrompt);
    for (const o of ["folder", "new", "host", "url"]) expect(tab(o)).toBeInTheDocument();
    expect(tab("folder")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("add-project-prompt")).toBeInTheDocument();
  });

  describe("New project", () => {
    it("previews the folder, creates it and adds it like a typed path", async () => {
      const { request, call } = fakeHost();
      const ondone = vi.fn();
      render(AddProjectPrompt, { props: { initial: "new", ondone } });
      const field = screen.getByTestId("add-project-new-name");
      expect(field).toHaveAccessibleName(en["project.new.label"]);
      await userEvent.type(field, "shop");
      expect(await screen.findByTestId("add-project-new-preview")).toHaveTextContent(`Creates ${ROOT}/shop`);
      expect(screen.getByTestId("add-project-root")).toHaveTextContent(ROOT);
      await userEvent.click(screen.getByTestId("add-project-new-submit"));

      expect(request).toHaveBeenCalledWith("project_create", { name: "shop" });
      expect(call).toHaveBeenCalledWith({ op: "project_add", path: `${ROOT}/shop` });
      await waitFor(() => expect(daemon.state.activeProjectId).toBe("p-shop"));
      expect(ondone).toHaveBeenCalled();
      expect(field).toHaveValue("");
    });

    it.each([
      ["a/b", "project.new.error.separator"],
      ["..", "project.new.error.dots"],
      ["x..y", "project.new.error.dots"],
      ["CON", "project.new.error.reserved"],
      ["lpt1.txt", "project.new.error.reserved"],
      [".hidden", "project.new.error.invalid"],
      ["-rf", "project.new.error.invalid"],
      ["what?", "project.new.error.invalid"],
    ] as const)("refuses the name %j before anything is made", async (name, key) => {
      const { request } = fakeHost();
      render(AddProjectPrompt, { props: { initial: "new" } });
      await userEvent.type(screen.getByTestId("add-project-new-name"), name);
      expect(await screen.findByTestId("add-project-new-error")).toHaveTextContent(en[key]);
      expect(screen.getByTestId("add-project-new-submit")).toBeDisabled();
      expect(request).not.toHaveBeenCalledWith("project_create", expect.anything());
    });

    it("refuses a folder that already exists, in the UI's language", async () => {
      const { request } = fakeHost();
      render(AddProjectPrompt, { props: { initial: "new" } });
      await userEvent.type(screen.getByTestId("add-project-new-name"), "taken");
      expect(await screen.findByTestId("add-project-new-error")).toHaveTextContent(en["project.new.error.exists"]);
      // Creating anyway (the folder appeared after the preview) shows the host's refusal.
      await userEvent.click(screen.getByTestId("add-project-new-submit"));
      expect(request).toHaveBeenCalledWith("project_create", { name: "taken" });
      expect(await screen.findByRole("alert")).toHaveTextContent(en["project.new.error.exists"]);
      expect(daemon.state.projects.filter((p) => !p.scratch)).toEqual([]);

      cleanup();
      i18n.setExperimental(["arabic"]);
      i18n.setLocale("ar");
      render(AddProjectPrompt, { props: { initial: "new" } });
      await userEvent.type(screen.getByTestId("add-project-new-name"), "taken");
      expect(await screen.findByTestId("add-project-new-error")).toHaveTextContent(ar["project.new.error.exists"]);
    });
  });

  describe("Git URL", () => {
    it("clones with progress into the projects root and adds the folder", async () => {
      const { request, call } = fakeHost();
      render(AddProjectPrompt, { props: { initial: "url" } });
      const field = screen.getByTestId("add-project-url");
      expect(field).toHaveAccessibleName(en["project.url.label"]);
      await userEvent.type(field, "https://github.com/octo/shop.git");
      expect(await screen.findByTestId("add-project-url-preview")).toHaveTextContent(`Clones into ${ROOT}/shop`);
      await userEvent.click(screen.getByTestId("add-project-url-submit"));

      const progress = await screen.findByTestId("add-project-clone-progress");
      const cloneCall = request.mock.calls.find(([c]) => c === "project_clone");
      const requestId = (cloneCall?.[1] as { requestId: string }).requestId;
      expect(cloneCall?.[1]).toEqual({ url: "https://github.com/octo/shop.git", requestId });
      // Progress arrives as host events with only the request id, a phase and a percentage.
      const effects = applyBatch(daemon.state, [{ kind: "shell.clone_progress", requestId, phase: "receiving", percent: 45 }]);
      for (const effect of effects) handleEffect(effect, daemon, ui);
      await waitFor(() => expect(progress).toHaveTextContent("Receiving objects: 45%"));
      expect(tab("new")).toBeDisabled();

      finishClone?.("ok");
      await waitFor(() => expect(call).toHaveBeenCalledWith({ op: "project_add", path: `${ROOT}/shop` }));
      await waitFor(() => expect(daemon.state.activeProjectId).toBe("p-shop"));
      expect(screen.queryByTestId("add-project-clone-progress")).toBeNull();
      expect(cloneProgress.byRequest[requestId]).toBeUndefined();
    });

    it("Cancel stops the clone and adds nothing", async () => {
      const { request, call } = fakeHost();
      render(AddProjectPrompt, { props: { initial: "url" } });
      await userEvent.type(screen.getByTestId("add-project-url"), "git@github.com:octo/blog.git");
      await userEvent.click(screen.getByTestId("add-project-url-submit"));
      await userEvent.click(await screen.findByTestId("add-project-clone-cancel"));
      expect(request).toHaveBeenCalledWith("project_clone_cancel", { requestId: expect.any(String) });
      await waitFor(() => expect(screen.queryByTestId("add-project-clone-progress")).toBeNull());
      expect(call).not.toHaveBeenCalledWith(expect.objectContaining({ op: "project_add" }));
      expect(ui.notice?.message).toBe(en["project.clone.cancelled"]);
    });

    it.each([
      ["file:///etc/repo", "project.url.error.transport"],
      ["ext::sh%20-c%20touch", "project.url.error.transport"],
      ["http://example.com/a/b.git", "project.url.error.transport"],
      ["--upload-pack=touch", "project.url.error.invalid"],
      ["-uhttps://x/y", "project.url.error.invalid"],
      ["/home/dev/repo", "project.url.error.local"],
      ["C:\\code\\repo", "project.url.error.local"],
      ["https://user:token@github.com/o/r.git", "project.url.error.credentials"],
    ] as const)("refuses %j before anything runs", async (url, key) => {
      const { request } = fakeHost();
      render(AddProjectPrompt, { props: { initial: "url" } });
      await userEvent.click(screen.getByTestId("add-project-url"));
      await userEvent.paste(url);
      expect(await screen.findByTestId("add-project-url-error")).toHaveTextContent(en[key]);
      expect(screen.getByTestId("add-project-url-submit")).toBeDisabled();
      expect(request).not.toHaveBeenCalledWith("project_clone", expect.anything());
      expect(request).not.toHaveBeenCalledWith("project_clone_preview", expect.anything());
    });

    it("refuses a clone whose folder already exists", async () => {
      fakeHost();
      render(AddProjectPrompt, { props: { initial: "url" } });
      await userEvent.type(screen.getByTestId("add-project-url"), "https://gitlab.com/group/taken.git");
      expect(await screen.findByTestId("add-project-url-error")).toHaveTextContent(en["project.new.error.exists"]);
    });
  });

  describe("From GitHub or GitLab", () => {
    it("picks an account and a repository, searches, and clones it over https", async () => {
      const { request, call } = fakeHost();
      render(AddProjectPrompt, { props: { initial: "host" } });
      const select = await screen.findByTestId("add-project-host-select");
      expect(select).toHaveAccessibleName(en["project.host.label"]);
      // Only GitHub and GitLab accounts are offered.
      expect(within(select).getAllByRole("option").map((o) => o.textContent)).toEqual(["GitHub · octo", "GitLab (gitlab.example.com) · dev"]);
      const repos = await screen.findByTestId("add-project-host-repos");
      expect(within(repos).getAllByRole("radio").map((r) => r.getAttribute("data-repo"))).toEqual(["octo/shop", "octo/blog"]);

      await userEvent.type(screen.getByTestId("add-project-host-search"), "blo");
      expect(within(repos).getAllByRole("radio")).toHaveLength(1);
      await userEvent.click(within(repos).getByRole("radio", { name: "octo/blog" }));
      expect(await screen.findByTestId("add-project-host-preview")).toHaveTextContent(`Clones into ${ROOT}/blog`);
      await userEvent.click(screen.getByTestId("add-project-host-submit"));
      await waitFor(() => expect(request).toHaveBeenCalledWith("project_clone", { url: "https://github.com/octo/blog.git", requestId: expect.any(String) }));
      finishClone?.("ok");
      await waitFor(() => expect(call).toHaveBeenCalledWith({ op: "project_add", path: `${ROOT}/blog` }));

      // Another account lists its own repositories.
      cleanup();
      render(AddProjectPrompt, { props: { initial: "host" } });
      await userEvent.selectOptions(await screen.findByTestId("add-project-host-select"), "gl1");
      const other = await screen.findByTestId("add-project-host-repos");
      expect(within(other).getAllByRole("radio").map((r) => r.getAttribute("data-repo"))).toEqual(["team/api"]);
    });

    it("points to Connectors when no GitHub or GitLab account is connected", async () => {
      fakeHost().call.mockResolvedValue({ accounts: [] });
      render(AddProjectPrompt, { props: { initial: "host" } });
      expect(await screen.findByTestId("add-project-host-none")).toHaveTextContent(en["project.host.none"]);
      await userEvent.click(screen.getByTestId("add-project-host-connect"));
      expect(ui.settingsOpen).toBe(true);
      ui.closeView();
    });
  });

  it.each(["folder", "new", "host", "url"] as const)("every control of %s has a name and a test id", async (initial) => {
    fakeHost();
    daemon.state.projects.push({ id: "scratch", name: "Scratch", scratch: true } as never);
    render(AddProjectPrompt, { props: { initial } });
    if (initial === "host") await screen.findByTestId("add-project-host-repos");
    if (initial !== "folder") await screen.findByTestId("add-project-root");
    const { inspected, problems } = auditControls(document.body);
    expect(inspected).toBeGreaterThan(4);
    expect(problems).toEqual([]);
  });

  it("Start without a project opens the scratch thread", async () => {
    fakeHost();
    daemon.state.projects.push({ id: "scratch", name: "Scratch", scratch: true, branch: null, pr: null, status: "idle", currentTask: "", activeSubThreads: 0, pendingDecisions: 0, completed: false } as never);
    const ondone = vi.fn();
    render(AddProjectPrompt, { props: { ondone } });
    await userEvent.click(screen.getByTestId("add-project-scratch"));
    expect(daemon.state.activeProjectId).toBe("scratch");
    expect(ondone).toHaveBeenCalled();
  });
});

describe("Add project targets (the computer each option runs on)", () => {
  beforeEach(() => { resetDaemon(true); i18n.setLocale("en"); });
  afterEach(() => { cleanup(); vi.restoreAllMocks(); resetDaemon(false); });

  /** A stand-in for a paired computer: records each step instead of running it here. */
  function otherComputer() {
    const steps: string[] = [];
    const add = (path: string) => {
      steps.push(`addFolder ${path}`);
      daemon.state.activeProjectId = null;
      return Promise.resolve(undefined);
    };
    const target: AddProjectTarget = {
      id: "studio-mac",
      label: () => "Studio Mac",
      pickFolder: async () => { steps.push("pickFolder"); return undefined; },
      addFolder: add,
      projectsRoot: async () => ({ path: "/Users/other/Code", isDefault: false }),
      setProjectsRoot: async () => ({ path: "/Users/other/Code", isDefault: false }),
      pickProjectsRoot: async () => null,
      previewNew: async (name) => ({ path: `/Users/other/Code/${name}` }),
      previewClone: async (url) => ({ path: `/Users/other/Code/${url.split("/").pop()?.replace(/\.git$/, "")}` }),
      create: async (name) => { steps.push(`create ${name}`); return { path: `/Users/other/Code/${name}` }; },
      clone: async (url) => { steps.push(`clone ${url}`); return { path: "/Users/other/Code/shop" }; },
      cancelClone: async () => true,
      cloneHosts: async () => [{ accountId: "gh-other", kind: "github", host: "github.com", label: "GitHub · other" }],
      hostRepos: async () => ["other/shop"],
    };
    return { target, steps };
  }

  it("shows no computer selector while this computer is the only target", () => {
    const { request } = fakeHost();
    expect(addProjectTargets.list.map((t) => t.id)).toEqual([THIS_COMPUTER]);
    render(AddProjectPrompt, { props: { initial: "new" } });
    expect(screen.queryByTestId("add-project-target")).toBeNull();
    expect(screen.getByTestId("add-project-options")).toHaveAttribute("data-target", THIS_COMPUTER);
    expect(request).toHaveBeenCalledWith("projects_root_get", {});
  });

  it("runs every option's steps on the chosen computer, and nothing on this one", async () => {
    const { request, call } = fakeHost();
    const { target, steps } = otherComputer();
    const unregister = addProjectTargets.register(target);
    try {
      render(AddProjectPrompt, { props: { initial: "new" } });
      const select = screen.getByTestId("add-project-target");
      expect(select).toHaveAccessibleName(en["project.target.label"]);
      expect(select).toHaveValue(THIS_COMPUTER);
      expect(within(select).getAllByRole("option").map((o) => o.textContent)).toEqual([en["project.target.thisComputer"], "Studio Mac"]);
      await userEvent.selectOptions(select, "studio-mac");
      request.mockClear();
      call.mockClear();

      // New project: preview, root, create and add, all on the other computer.
      await userEvent.type(screen.getByTestId("add-project-new-name"), "shop");
      expect(await screen.findByTestId("add-project-new-preview")).toHaveTextContent("Creates /Users/other/Code/shop");
      expect(screen.getByTestId("add-project-root")).toHaveTextContent("/Users/other/Code");
      await userEvent.click(screen.getByTestId("add-project-new-submit"));
      await waitFor(() => expect(steps).toEqual(["create shop", "addFolder /Users/other/Code/shop"]));

      // Local folder: the folder dialog and a typed path.
      steps.length = 0;
      await userEvent.click(tab("folder"));
      await userEvent.click(screen.getByTestId("add-project-prompt"));
      await userEvent.type(screen.getByTestId("add-project-path"), "/Users/other/app{Enter}");
      await waitFor(() => expect(steps).toEqual(["pickFolder", "addFolder /Users/other/app"]));

      // Git URL.
      steps.length = 0;
      await userEvent.click(tab("url"));
      await userEvent.type(screen.getByTestId("add-project-url"), "https://github.com/other/shop.git");
      await userEvent.click(screen.getByTestId("add-project-url-submit"));
      await waitFor(() => expect(steps).toEqual(["clone https://github.com/other/shop.git", "addFolder /Users/other/Code/shop"]));

      // From GitHub or GitLab: that computer's own accounts and repositories.
      steps.length = 0;
      await userEvent.click(tab("host"));
      const repos = await screen.findByTestId("add-project-host-repos");
      expect(screen.getByTestId("add-project-host-select")).toHaveDisplayValue("GitHub · other");
      await userEvent.click(within(repos).getByRole("radio", { name: "other/shop" }));
      await userEvent.click(screen.getByTestId("add-project-host-submit"));
      await waitFor(() => expect(steps).toEqual(["clone https://github.com/other/shop.git", "addFolder /Users/other/Code/shop"]));

      // Nothing ran on this computer.
      expect(request).not.toHaveBeenCalled();
      expect(call).not.toHaveBeenCalled();
      expect(auditControls(document.body).problems).toEqual([]);
    } finally {
      unregister();
    }
    expect(addProjectTargets.list.map((t) => t.id)).toEqual([THIS_COMPUTER]);
  });
});

describe("Add project checks (feedback while typing)", () => {
  it("project names", () => {
    expect(projectNameError("shop-utils")).toBeNull();
    expect(projectNameError("My App 2")).toBeNull();
    expect(projectNameError("مشروعي")).toBeNull();
    expect(projectNameError("console")).toBeNull();
    expect(projectNameError("")).toBe("project.new.error.empty");
    expect(projectNameError("a\\b")).toBe("project.new.error.separator");
    expect(projectNameError("nul.tar.gz")).toBe("project.new.error.reserved");
    expect(projectNameError("trailing.")).toBe("project.new.error.invalid");
    expect(projectNameError("x".repeat(101))).toBe("project.new.error.invalid");
  });

  it("Git URLs", () => {
    expect(checkGitUrl("https://github.com/o/r.git")).toEqual({ ok: true, name: "r" });
    expect(checkGitUrl("ssh://git@host.example:2222/o/r")).toEqual({ ok: true, name: "r" });
    expect(checkGitUrl("git@github.com:o/r.git")).toEqual({ ok: true, name: "r" });
    expect(checkGitUrl("")).toEqual({ ok: false, error: "project.url.error.empty" });
    expect(checkGitUrl("git://host/o/r")).toEqual({ ok: false, error: "project.url.error.transport" });
    expect(checkGitUrl("fd::17")).toEqual({ ok: false, error: "project.url.error.transport" });
    expect(checkGitUrl("ssh://-oProxyCommand=x@host/o/r")).toEqual({ ok: false, error: "project.url.error.invalid" });
    expect(checkGitUrl("git@-evil:repo")).toEqual({ ok: false, error: "project.url.error.invalid" });
    expect(checkGitUrl("host:-repo")).toEqual({ ok: false, error: "project.url.error.invalid" });
    expect(checkGitUrl("https://github.com/o/r?x=1")).toEqual({ ok: false, error: "project.url.error.invalid" });
    expect(checkGitUrl("https://tok@github.com/o/r")).toEqual({ ok: false, error: "project.url.error.credentials" });
    expect(checkGitUrl("https://github.com/o/CON.git")).toEqual({ ok: false, error: "project.url.error.name" });
    expect(checkGitUrl("./repo")).toEqual({ ok: false, error: "project.url.error.local" });
  });

  it("host repositories", () => {
    expect(repoCloneUrl("github.com", "octo/shop")).toBe("https://github.com/octo/shop.git");
    expect(filterRepos(["octo/shop", "octo/blog"], " SHO ")).toEqual(["octo/shop"]);
    expect(filterRepos(["a", "b"], "")).toEqual(["a", "b"]);
  });
});

describe("Settings › Projects folder", () => {
  beforeEach(() => resetDaemon(true));
  afterEach(() => { cleanup(); vi.restoreAllMocks(); resetDaemon(false); });

  it("shows the root, saves a typed one, refuses a hidden one and goes back to the default", async () => {
    let saved: string | null = null;
    const request = vi.spyOn(daemon, "request").mockImplementation((async (command: CommandName, args: Record<string, unknown>) => {
      if (command === "projects_root_get") return { path: saved ?? ROOT, isDefault: saved === null };
      if (command === "projects_root_set") {
        const path = args["path"] as string | null;
        if (path?.includes("/.")) throw new TransportError("PROJECT.ROOT_INVALID", "refused");
        saved = path;
        return { path: saved ?? ROOT, isDefault: saved === null };
      }
      throw new Error(`unexpected ${command}`);
    }) as never);
    render(ProjectsRootSetting);
    expect(await screen.findByTestId("projects-root-path")).toHaveTextContent(ROOT);
    expect(screen.getByTestId("projects-root-default")).toBeInTheDocument();
    expect(screen.queryByTestId("projects-root-reset")).toBeNull();
    const field = screen.getByTestId("projects-root-input");
    expect(field).toHaveAccessibleName(en["project.root.input"]);

    await userEvent.type(field, "~/.tamma/projects{Enter}");
    expect(await screen.findByRole("alert")).toHaveTextContent(en["project.root.error.invalid"]);

    await userEvent.clear(field);
    await userEvent.type(field, "/home/dev/code{Enter}");
    await waitFor(() => expect(screen.getByTestId("projects-root-path")).toHaveTextContent("/home/dev/code"));
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByTestId("projects-root-default")).toBeNull();

    await userEvent.click(screen.getByTestId("projects-root-reset"));
    expect(request).toHaveBeenLastCalledWith("projects_root_set", { path: null });
    await waitFor(() => expect(screen.getByTestId("projects-root-path")).toHaveTextContent(ROOT));
    expect(auditControls(document.body).problems).toEqual([]);
  });
});
