import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it } from "vitest";
import ProviderModelsSection from "./ProviderModelsSection.svelte";
import { ProviderSettingsStore, type InstanceModelPrefs } from "./providerStore.svelte";

afterEach(() => { cleanup(); localStorage.clear(); });

function picker(discoveredModels: string[], settings: Partial<InstanceModelPrefs> = {}) {
  const id = "test-account";
  const store = new ProviderSettingsStore(localStorage);
  store.updateModelPrefs(id, settings);
  const save = (patch: Partial<InstanceModelPrefs>) => store.updateModelPrefs(id, patch);
  const props = () => ({
    instanceId: id, driver: "codex", discoveredModels, ...store.prefsFor(id),
    onHiddenModelsChange: (hiddenModels: string[]) => save({ hiddenModels }),
    onCustomModelsChange: (customModels: string[]) => save({ customModels }),
    onModelOrderChange: (modelOrder: string[]) => save({ modelOrder }),
    onToggleFavorite: (model: string) => {
      const current = store.prefsFor(id).favoriteModels;
      save({ favoriteModels: current.includes(model) ? current.filter(v => v !== model) : [...current, model] });
    }, onRefreshModels: async () => {},
  });
  const view = render(ProviderModelsSection, { props: props() });
  return { refresh: () => view.rerender(props()), saved: () => new ProviderSettingsStore(localStorage).prefsFor(id) };
}

it("moves models within their group and keeps hidden models outside the visible picker", async () => {
  const { refresh, saved } = picker(["alpha", "beta", "gamma"]);
  await fireEvent.click(screen.getByTestId("provider-model-down-alpha"));
  await refresh();
  expect(saved().modelOrder).toEqual(["beta", "alpha", "gamma"]);
  await fireEvent.click(screen.getByTestId("provider-model-up-alpha"));
  await refresh();
  expect(saved().modelOrder).toEqual(["alpha", "beta", "gamma"]);
  await fireEvent.click(screen.getByTestId("provider-model-visible-gamma"));
  await refresh();
  expect(saved().hiddenModels).toEqual(["gamma"]);
  expect(screen.getByTestId("provider-model-visible-gamma")).toHaveAttribute("aria-checked", "false");
  expect(screen.queryByTestId("provider-model-up-gamma")).toBeNull();
  expect(screen.getByTestId("provider-model-down-beta")).toBeDisabled();
  await fireEvent.click(screen.getByTestId("provider-models-toggle-all"));
  await refresh();
  expect(new Set(saved().hiddenModels)).toEqual(new Set(["alpha", "beta", "gamma"]));
  await fireEvent.click(screen.getByRole("button", { name: "Show all" }));
  expect(saved().hiddenModels).toEqual([]);
});

it("rejects duplicate slugs, discards cancelled drafts, and removes a favorite custom model from every list", async () => {
  const { refresh, saved } = picker(["alpha"], { modelOrder: ["custom", "alpha"] });
  await fireEvent.click(screen.getByTestId("add-custom-model-toggle"));
  await fireEvent.input(screen.getByTestId("custom-model-input"), { target: { value: "alpha" } });
  await fireEvent.click(screen.getByTestId("custom-model-submit"));
  expect(screen.getByRole("alert")).toHaveTextContent("already listed");
  expect(saved().customModels).toEqual([]);
  await fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  await fireEvent.click(screen.getByTestId("add-custom-model-toggle"));
  expect(screen.getByTestId("custom-model-input")).toHaveValue("");
  await fireEvent.input(screen.getByTestId("custom-model-input"), { target: { value: " custom " } });
  await fireEvent.click(screen.getByTestId("custom-model-submit"));
  await refresh();
  expect(saved().customModels).toEqual(["custom"]);
  await fireEvent.click(screen.getByTestId("provider-model-favorite-custom"));
  await refresh();
  expect(screen.getByTestId("provider-model-favorite-custom")).toHaveAttribute("aria-pressed", "true");
  await fireEvent.click(screen.getByTestId("provider-model-remove-custom"));
  await refresh();
  expect(saved()).toEqual({ customModels: [], favoriteModels: [], hiddenModels: [], modelOrder: ["alpha"] });
  expect(screen.queryByTestId("provider-model-remove-custom")).toBeNull();
});

it("filters large catalogs without enabling reordering across missing rows", async () => {
  picker(Array.from({ length: 10 }, (_, i) => "model-" + i));
  const filter = screen.getByRole("searchbox");
  await fireEvent.input(filter, { target: { value: " MODEL-8 " } });
  expect(screen.getByText("model-8")).toBeInTheDocument();
  expect(screen.queryByText("model-9")).toBeNull();
  expect(screen.queryByTestId("provider-model-up-model-8")).toBeNull();
  await fireEvent.input(filter, { target: { value: "absent" } });
  expect(screen.getByText("No models match your filter.")).toBeInTheDocument();
  await fireEvent.input(filter, { target: { value: "" } });
  expect(screen.getByTestId("provider-model-up-model-8")).toBeEnabled();
});
