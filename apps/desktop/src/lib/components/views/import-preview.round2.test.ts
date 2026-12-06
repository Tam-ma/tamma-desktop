import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import LegacyImportModal from "./LegacyImportModal.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});
it("rejects relative paths and an unverified dry run before offering any commit", async () => {
  const request = vi.spyOn(daemon, "request").mockResolvedValue({ verified: false, export_id: "sample" });
  render(LegacyImportModal, { open: true });
  const path = await screen.findByTestId("legacy-import-path");
  await fireEvent.input(path, { target: { value: "./archive" } });
  await fireEvent.click(screen.getByTestId("legacy-import-preview"));
  expect(screen.getByRole("alert")).toHaveTextContent("absolute path");
  expect(request).not.toHaveBeenCalled();
  await fireEvent.input(path, { target: { value: " C:\\exports\\sample " } });
  await fireEvent.click(screen.getByTestId("legacy-import-preview"));
  expect(request).toHaveBeenCalledExactlyOnceWith("daemon_call", {
    op: { op: "import_legacy", archive_path: "C:\\exports\\sample", dry_run: true },
  });
  expect(screen.getByTestId("legacy-import-run")).toBeDisabled();
  await fireEvent.click(screen.getByTestId("legacy-import-reset"));
  expect(screen.getByTestId("legacy-import-path")).toHaveValue(" C:\\exports\\sample ");
  expect(screen.queryByRole("alert")).toBeNull();
});
it("retains the verified import checklist across status errors and refreshes it after sign-in", async () => {
  const item = { requirement_id: "tracker", display_name: "Tracker", integration_kind: "issues" };
  let complete = false;
  const request = vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    const { op } = args as { op: { op: string; dry_run?: boolean } };
    if (op.op === "import_reauth_complete") {
      complete = true;
      return {};
    }
    if (op.op === "import_status") {
      if (!complete) throw new Error("temporarily unavailable");
      return { imports: [{ reauth: [{ ...item, status: "completed" }] }] };
    }
    return op.dry_run
      ? { verified: true, counts: { project: 2 }, planned: [{ action: "create", kind: "project", id: "repo" }] }
      : { reauth: [item] };
  });
  render(LegacyImportModal, { open: true });
  await fireEvent.input(await screen.findByTestId("legacy-import-path"), {
    target: { value: "/exports/example" },
  });
  await fireEvent.click(screen.getByTestId("legacy-import-preview"));
  expect(screen.getByTestId("import-counts")).toHaveTextContent("project2");
  expect(screen.getByText("project repo", { exact: false })).toHaveTextContent("create project repo");
  await fireEvent.click(screen.getByTestId("legacy-import-run"));
  expect(request).toHaveBeenCalledWith("daemon_call", {
    op: { op: "import_legacy", archive_path: "/exports/example", dry_run: false },
  });
  expect(screen.getByTestId("reauth-progress")).toHaveTextContent("0/1");
  await fireEvent.click(screen.getByTestId("legacy-import-signed-in-tracker"));
  expect(request).toHaveBeenCalledWith("daemon_call", {
    op: { op: "import_reauth_complete", requirement_id: "tracker" },
  });
  expect(screen.getByTestId("reauth-progress")).toHaveTextContent("1/1");
  await fireEvent.click(screen.getByTestId("legacy-import-done"));
  expect(screen.getByTestId("legacy-import")).toHaveAttribute("data-state", "closed");
});

it("keeps the chosen archive and clears verification errors when the importer is reopened", async () => {
  vi.spyOn(daemon, "request").mockRejectedValue(new Error("Export unreadable"));
  const view = render(LegacyImportModal, { open: true });
  const input = await screen.findByTestId("legacy-import-path");
  await fireEvent.input(input, { target: { value: "/exports/missing.json" } });
  await fireEvent.click(screen.getByTestId("legacy-import-preview"));
  expect(screen.getByRole("alert")).toHaveTextContent("Export unreadable");
  await fireEvent.click(screen.getByRole("button", { name: "Close importer" }));
  await view.rerender({ open: true });
  expect(await screen.findByTestId("legacy-import-path")).toHaveValue("/exports/missing.json");
  expect(screen.queryByRole("alert")).toBeNull();
});
