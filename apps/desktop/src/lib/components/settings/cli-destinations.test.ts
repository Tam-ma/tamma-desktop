import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { CliInstallStatus } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import CliInstallPanel from "./CliInstallPanel.svelte";

const destinations = [
  { id: "local_bin", label: "~/.local/bin/tamma", description: "For this account" },
  { id: "usr_local_bin", label: "/usr/local/bin/tamma", description: "For all accounts" },
];
const available: CliInstallStatus = {
  platform: "macos", bundledAvailable: true, bundledPath: "/opt/Tamma/tamma", installed: false,
  installedPath: null, pathHint: null, onPath: false, targetOptions: destinations,
};

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

describe("command-line installer", () => {
  it("confirms the chosen system location, then displays the path actually installed", async () => {
    let installedPath: string | null = null;
    const request = vi.spyOn(daemon, "request").mockImplementation(async (command, args) => {
      if (command === "detect_system_tools") return [];
      if (command === "cli_install_status") return { ...available, installed: !!installedPath, installedPath };
      if (command === "cli_install" && "target" in args && args.target === "usr_local_bin") {
        installedPath = destinations[1]!.label;
        return { installed: true, installedPath, onPath: false, message: "Link installed", pathHint: "Open a new terminal." };
      }
      throw new Error("Unexpected installer request");
    });
    render(CliInstallPanel);
    await fireEvent.click(await screen.findByTestId("cli-install-target-usr_local_bin"));
    await fireEvent.click(screen.getByTestId("cli-install-button"));
    const confirm = screen.getByTestId("cli-install-confirm");
    expect(confirm).toHaveTextContent("Link tamma to /usr/local/bin/tamma?");
    expect(confirm).toHaveTextContent("administrator password");
    await fireEvent.click(screen.getByTestId("cli-install-cancel"));
    expect(request.mock.calls.some(([cmd]) => cmd === "cli_install")).toBe(false);
    await fireEvent.click(screen.getByTestId("cli-install-button"));
    await fireEvent.click(screen.getByTestId("cli-install-confirm-button"));
    expect(await screen.findByText("Installed at /usr/local/bin/tamma")).toBeInTheDocument();
    expect(screen.getByRole("status")).toHaveTextContent("Open a new terminal.");
    expect(request).toHaveBeenCalledWith("cli_install", { target: "usr_local_bin", confirmed: true });
  });

  it.each([new Error("Access denied"), "native failure"])("keeps Windows installation retryable after %s", async (failure) => {
    vi.spyOn(daemon, "request").mockImplementation(async command => {
      if (command === "detect_system_tools") return [];
      if (command === "cli_install_status") return { ...available, platform: "windows", targetOptions: [] };
      throw failure;
    });
    render(CliInstallPanel);
    await fireEvent.click(await screen.findByTestId("cli-install-button"));
    expect(screen.getByTestId("cli-install-confirm")).toHaveTextContent("Windows user PATH");
    await fireEvent.click(screen.getByTestId("cli-install-confirm-button"));
    expect(await screen.findByRole("alert")).toHaveTextContent(failure instanceof Error ? failure.message : "Could not install");
    expect(screen.getByTestId("cli-install-confirm-button")).toBeEnabled();
  });

  it("explains when a binary is unavailable and disables installation", async () => {
    vi.spyOn(daemon, "request").mockImplementation(async command => command === "detect_system_tools" ? [] : {
      ...available, targetOptions: [destinations[1]], bundledAvailable: false, bundledPath: null,
    });
    render(CliInstallPanel);
    expect(await screen.findByTestId("cli-install-button")).toBeDisabled();
    expect(screen.getByTestId("cli-install-panel")).toHaveTextContent("included in packaged app releases");
    expect(screen.getByTestId("cli-install-panel")).toHaveTextContent("Destination: /usr/local/bin/tamma");
  });

  // BUG: the status error is rendered only inside the branch requiring a successful status reply.
  it.fails("displays the native error when the initial status check fails", async () => {
    vi.spyOn(daemon, "request").mockImplementation(async command => {
      if (command === "detect_system_tools") return [];
      throw new Error("Status unavailable");
    });
    render(CliInstallPanel);
    await waitFor(() => expect(screen.queryByText("Checking command-line tool…")).toBeNull());
    expect(screen.queryByRole("alert")).toHaveTextContent("Status unavailable");
  });
});
