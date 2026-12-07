import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { ENVIRONMENTS, TARGET_KINDS, type EnvLabelWire } from "../../settings/environments";
import { daemon } from "../../stores/daemon.svelte";
import EnvironmentsPanel from "./EnvironmentsPanel.svelte";

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it.each(ENVIRONMENTS)("saves the %s database label and both profile flags, leaving undiscovered labels alone", async env => {
  let saved: EnvLabelWire[] = [];
  const discovered = TARGET_KINDS.map(kind => ({ kind, name: kind + "-one", environment: "unknown", labeled: false, detail: kind + " detail" }));
  vi.spyOn(daemon, "call").mockImplementation(async op => {
    if (op.op === "governance_environments_list") return { targets: discovered };
    if (op.op === "governance_environments_set") {
      saved = op.targets;
      return { targets: [...discovered, ...saved.map(row => ({ ...row, labeled: true }))] };
    }
    if (op.op === "governance_memory_list") return { entries: [] };
    throw new Error("Unexpected call");
  });
  render(EnvironmentsPanel);
  for (const kind of TARGET_KINDS) {
    expect(await screen.findByTestId("environments-" + kind)).toHaveTextContent(kind + " detail");
    expect(screen.getByTestId("environments-env-" + kind + "-one")).toHaveValue("prod");
  }
  const input = screen.getByTestId("environments-db-name");
  await fireEvent.input(input, { target: { value: " db-one " } });
  await fireEvent.click(screen.getByTestId("environments-db-add"));
  expect(screen.getByTestId("environments-save")).toBeDisabled();
  await fireEvent.input(input, { target: { value: " warehouse " } });
  await fireEvent.click(screen.getByTestId("environments-db-add"));
  expect(input).toHaveValue("");
  await fireEvent.change(screen.getByTestId("environments-env-warehouse"), { target: { value: env } });
  await fireEvent.click(screen.getByTestId("environments-read-only-warehouse"));
  await fireEvent.click(screen.getByTestId("environments-redacting-warehouse"));
  await fireEvent.click(screen.getByTestId("environments-save"));
  expect(await screen.findByRole("status")).toHaveTextContent(/saved/i);
  expect(saved).toEqual([{ kind: "db", name: "warehouse", environment: env, read_only_role: true, redacting: true }]);
  expect(screen.getByTestId("environments-env-warehouse")).toHaveValue(env);
  expect(screen.getByTestId("environments-save")).toBeDisabled();
});

it.each([new Error("Read failed"), "Read failed"])("shows a failed environment listing", async error => {
  // The remembered decisions below the labels read fine, so the one alert is the listing's.
  vi.spyOn(daemon, "call").mockImplementation(async op => {
    if (op.op === "governance_memory_list") return { entries: [] };
    throw error;
  });
  render(EnvironmentsPanel);
  expect(await screen.findByRole("alert")).toHaveTextContent("Read failed");
  expect(screen.getByTestId("environments-save")).toBeDisabled();
});

it.each([new Error("Write failed"), "Write failed"])("preserves dirty labels after a rejected write", async error => {
  vi.spyOn(daemon, "call").mockImplementation(async op => {
    if (op.op === "governance_environments_list") return { targets: [{ kind: "ssh", name: "ci" }] };
    if (op.op === "governance_memory_list") return { entries: [] };
    throw error;
  });
  render(EnvironmentsPanel);
  await fireEvent.change(await screen.findByTestId("environments-env-ci"), { target: { value: "qa" } });
  await fireEvent.click(screen.getByTestId("environments-save"));
  expect(await screen.findByRole("alert")).toHaveTextContent("Write failed");
  expect(screen.getByTestId("environments-env-ci")).toHaveValue("qa");
  expect(screen.getByTestId("environments-save")).toBeEnabled();
});
