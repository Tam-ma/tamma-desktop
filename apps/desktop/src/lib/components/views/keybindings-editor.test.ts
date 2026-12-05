import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it } from "vitest";
import { ui } from "../../stores/ui.svelte";
import KeybindingsEditor from "./KeybindingsEditor.svelte";

beforeEach(() => ui.resetBindings());
afterEach(() => {
  cleanup();
  ui.resetBindings();
});

it("keeps recording after a conflict, applies the replacement to the shortcut dispatcher, and resets it", async () => {
  render(KeybindingsEditor);
  await fireEvent.click(screen.getByTestId("binding-change-openPalette"));
  await fireEvent.keyDown(window, { key: "F6" });
  expect(screen.getByRole("alert")).toHaveTextContent("already used");
  await fireEvent.keyDown(window, { key: "F7" });
  expect(screen.getByTestId("binding-openPalette")).toHaveTextContent("F7");
  const event = new KeyboardEvent("keydown", { key: "F7" });
  expect(ui.keys.resolve(event, false)).toBe("openPalette");
  await fireEvent.click(screen.getByTestId("binding-reset-openPalette"));
  expect(ui.keys.resolve(event, false)).toBeNull();
  expect(screen.getByTestId("binding-reset-openPalette")).toBeDisabled();
});

it("Escape cancels recording and Reset all clears changes across actions", async () => {
  render(KeybindingsEditor);
  for (const [action, key] of [["openUsage", "F8"], ["openPalette", "F7"]]) {
    await fireEvent.click(screen.getByTestId("binding-change-" + action));
    await fireEvent.keyDown(window, { key });
  }
  await fireEvent.click(screen.getByTestId("binding-change-openUsage"));
  await fireEvent.keyDown(window, { key: "Escape" });
  expect(screen.getByTestId("binding-openUsage")).toHaveTextContent("F8");
  await fireEvent.click(screen.getByTestId("bindings-reset-all"));
  for (const action of ["openUsage", "openPalette"]) expect(screen.getByTestId("binding-reset-" + action)).toBeDisabled();
});
