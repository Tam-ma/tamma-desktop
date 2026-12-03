/**
 * Add project: a person can type or paste a folder path next to the folder
 * dialog and drag-and-drop (#243). The shell trims it, expands `~` and refuses
 * a relative path; the daemon checks it exactly as a folder picked in the dialog.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ar } from "../../i18n/catalog.ar";
import { en } from "../../i18n/catalog.en";
import { i18n } from "../../i18n/i18n.svelte";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { TransportError } from "../../ipc/transport";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import AddProjectPrompt from "../shell/AddProjectPrompt.svelte";

function resetDaemon(live = true): void {
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  daemon.connection.phase = live ? "connected" : "idle";
  daemon.state.live = live
    ? { state: "connected", daemon: null, reason: null }
    : { state: "disconnected", daemon: null, reason: "offline" };
}

/** A daemon that registers any absolute path and refuses the rest like the shell does. */
function fakeDaemon() {
  return vi.spyOn(daemon, "call").mockImplementation(async (op: DaemonOp) => {
    if (op.op !== "project_add") return {};
    const raw = (op.path ?? "").trim().replace(/^(["'`])(.*)\1$/, "$2").trim();
    if (!raw.startsWith("/") && !raw.startsWith("~")) throw new TransportError("PROJECT.PATH_RELATIVE", "relative");
    if (raw.endsWith("/missing")) throw new TransportError("DAEMON.INVALID_PARAMS", "path does not exist");
    const name = raw.split("/").pop() ?? raw;
    return { project_id: `p-${name}`, name, path: raw };
  });
}

const field = () => screen.getByTestId("add-project-path");
const submit = () => screen.getByTestId("add-project-path-submit");

describe("Add project: a typed or pasted folder path", () => {
  beforeEach(() => {
    resetDaemon(true);
    i18n.setLocale("en");
  });
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    i18n.setLocale("en");
    i18n.setExperimental([]);
    resetDaemon(false);
  });

  it("adds the project from a typed valid path and clears the field", async () => {
    const call = fakeDaemon();
    render(AddProjectPrompt);
    expect(field()).toHaveAccessibleName(en["project.path.label"]);
    expect(submit()).toHaveAccessibleName(en["project.path.add"]);
    expect(submit()).toBeDisabled();

    await userEvent.type(field(), "/Users/me/shop-utils");
    await userEvent.click(submit());

    expect(call).toHaveBeenCalledWith({ op: "project_add", path: "/Users/me/shop-utils" });
    await waitFor(() => expect(daemon.state.activeProjectId).toBe("p-shop-utils"));
    const project = daemon.state.projects.find((p) => p.id === "p-shop-utils");
    expect(project).toMatchObject({ registered: true, repoPath: "/Users/me/shop-utils" });
    expect(field()).toHaveValue("");
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("Enter in the field adds the project too", async () => {
    const call = fakeDaemon();
    render(AddProjectPrompt);
    await userEvent.type(field(), "~/code/app{Enter}");
    expect(call).toHaveBeenCalledWith({ op: "project_add", path: "~/code/app" });
    await waitFor(() => expect(daemon.state.activeProjectId).toBe("p-app"));
  });

  it("a pasted path in quotes works", async () => {
    const call = fakeDaemon();
    render(AddProjectPrompt);
    await userEvent.click(field());
    await userEvent.paste('  "/Users/me/my app"  ');
    await userEvent.click(submit());

    // The shell trims the quotes and whitespace (see `typed_folder` in daemon_ops.rs).
    expect(call).toHaveBeenCalledWith({ op: "project_add", path: '  "/Users/me/my app"  ' });
    await waitFor(() => expect(daemon.state.activeProjectId).toBe("p-my app"));
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("a relative path shows a clear error, in the UI's language", async () => {
    fakeDaemon();
    render(AddProjectPrompt);
    await userEvent.type(field(), "code/app");
    await userEvent.click(submit());
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent(en["project.path.relative"]);
    expect(field()).toHaveAttribute("aria-invalid", "true");
    expect(field()).toHaveAccessibleDescription(en["project.path.relative"]);
    expect(field()).toHaveValue("code/app");
    expect(daemon.state.projects.filter((p) => !p.scratch)).toEqual([]);

    // Editing the path clears the error.
    await userEvent.type(field(), "x");
    expect(screen.queryByRole("alert")).toBeNull();

    cleanup();
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    render(AddProjectPrompt);
    await userEvent.type(field(), "./app");
    await userEvent.click(submit());
    expect(await screen.findByRole("alert")).toHaveTextContent(ar["project.path.relative"]);
  });

  it("an invalid path shows the same error the dialog's folder would", async () => {
    fakeDaemon();
    render(AddProjectPrompt);
    await userEvent.type(field(), "/Users/me/missing");
    await userEvent.click(submit());
    expect(await screen.findByRole("alert")).toHaveTextContent("path does not exist");
    expect(daemon.state.projects.filter((p) => !p.scratch)).toEqual([]);
  });

  it("is disabled while Tamma isn't connected", () => {
    resetDaemon(false);
    render(AddProjectPrompt);
    expect(field()).toBeDisabled();
    expect(submit()).toBeDisabled();
  });
});
