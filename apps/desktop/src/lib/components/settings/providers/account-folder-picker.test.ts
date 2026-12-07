import { invoke } from "@tauri-apps/api/core";
import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import AccountFolder from "./AccountFolder.svelte";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
afterEach(() => { cleanup(); vi.mocked(invoke).mockReset(); });

it("keeps a typed folder on cancel or picker failure, then selects the returned folder", async () => {
  const choices: string[] = [];
  render(AccountFolder, { custom: true, home: "isolated", onPick: () => choices.push("changed") });
  await fireEvent.change(screen.getByTestId("account-folder-mode"), { target: { value: "custom" } });
  const input = screen.getByTestId("account-folder-path");
  await fireEvent.input(input, { target: { value: "/fixtures/typed" } });
  const browse = screen.getByTestId("account-folder-browse");
  vi.mocked(invoke).mockResolvedValueOnce(null).mockRejectedValueOnce(new Error("No folder picker")).mockResolvedValueOnce("/fixtures/chosen");
  await fireEvent.click(browse);
  expect(input).toHaveValue("/fixtures/typed");
  await fireEvent.click(browse);
  expect(await screen.findByRole("alert")).toHaveTextContent("No folder picker");
  expect(input).toHaveValue("/fixtures/typed");
  expect(choices).toHaveLength(2);
  await fireEvent.click(browse);
  expect(input).toHaveValue("/fixtures/chosen");
  expect(screen.queryByRole("alert")).toBeNull();
  expect(choices).toHaveLength(3);
  await fireEvent.change(screen.getByTestId("account-folder-mode"), { target: { value: "system" } });
  expect(screen.queryByTestId("account-folder-path")).toBeNull();
});
