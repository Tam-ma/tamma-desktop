import { expect, it, vi } from "vitest";
import { cloneConfig, DEFAULT_CONFIG } from "../config/studio";
import { DaemonStore } from "./daemon.svelte";

it("expands a saved role's legacy model across current accounts and preserves unlisted models", async () => {
  const store = new DaemonStore();
  const saved = cloneConfig(DEFAULT_CONFIG);
  saved.tasks.coding = ["vendor/small", "other/remote"];
  vi.spyOn(store, "call").mockImplementation(async op => {
    if (op.op === "governance_dial_get") return { value: 75 };
    if (op.op === "config_resolve") return { studio: saved, generation: 2 };
    if (op.op === "provider_account_list") return { accounts: ["one", "two"].map(instance_id => ({ instance_id, vendor: "vendor", models: ["small"] })) };
    if (op.op === "config_provenance") return { winning_layer: "local" };
    return {};
  });
  await store.loadStudio();
  expect(store.state.config.tasks.coding).toEqual(["vendor/small#one", "vendor/small#two", "other/remote"]);
});

it("rejects every local edit error together before starting a write", async () => {
  const store = new DaemonStore();
  const call = vi.spyOn(store, "call");
  const edited = cloneConfig(DEFAULT_CONFIG);
  edited.autonomy = 104;
  edited.switching.failoverAtPct = 20;
  await expect(store.applyConfig(edited, 0, "")).rejects.toThrow(
    "autonomy must be an integer from 0 to 100\nfailover threshold must be an integer from 50 to 100",
  );
  expect(call).not.toHaveBeenCalled();
  expect(store.state.config).toEqual(DEFAULT_CONFIG);
});

it("discards an older settings read after a newer read has published", async () => {
  const store = new DaemonStore();
  let first = true;
  let finish!: (value: object) => void;
  const latest = cloneConfig(DEFAULT_CONFIG);
  latest.switching.failoverAtPct = 97;
  vi.spyOn(store, "call").mockImplementation(async op => {
    if (op.op === "provider_account_list") return { accounts: [] };
    if (op.op === "governance_dial_get") return { value: 75 };
    if (op.op !== "config_resolve") return {};
    if (!first) return { studio: latest, generation: 2 };
    first = false;
    return new Promise<object>(resolve => { finish = resolve; });
  });
  const older = store.loadStudio();
  await store.loadStudio();
  finish({ studio: DEFAULT_CONFIG, generation: 1 });
  await older;
  expect(store.state.config.switching.failoverAtPct).toBe(97);
});

it("clears the composer and picker when the account list and routing order cannot be read", async () => {
  const store = new DaemonStore();
  let available = true;
  vi.spyOn(store, "call").mockImplementation(async op => {
    if (!available) throw new Error("Disconnected");
    if (op.op === "provider_account_list") return { accounts: [{ instance_id: "saved", vendor: "vendor", account: "Project", models: ["small"] }] };
    return {};
  });
  await store.loadChatProvider();
  expect(store.chatModel?.instance_id).toBe("saved");
  expect(store.modelCatalog).toHaveLength(1);
  available = false;
  await expect(store.loadChatProvider()).resolves.toBeNull();
  expect(store.chatModel).toBeNull();
  expect(store.modelCatalog).toEqual([]);
});

it("retains the selected project's chat model when the prior project's routing reply arrives", async () => {
  const store = new DaemonStore();
  let finish!: (value: unknown) => void;
  vi.spyOn(store, "call").mockImplementation(async op => {
    if (op.op === "provider_account_list") return { accounts: ["first", "second"].map(instance_id => ({ instance_id, vendor: "vendor", models: ["small"] })) };
    if (op.op !== "routing_simulate") return {};
    if (op.project_id === "alpha") return new Promise(resolve => { finish = resolve; });
    return { status: "selected", selected: { instance_id: "second", model: "small" } };
  });
  store.state.activeProjectId = "alpha";
  const older = store.loadChatProvider();
  store.state.activeProjectId = "beta";
  await store.loadChatProvider();
  expect(store.chatModel).toEqual({ instance_id: "second", model: "small" });
  finish({ status: "selected", selected: { instance_id: "first", model: "small" } });
  await older;
  expect(store.state.activeProjectId).toBe("beta");
  expect(store.chatModel).toEqual({ instance_id: "second", model: "small" });
});

it("drops a chat-provider reply that arrives after the connection stopped", async () => {
  const store = new DaemonStore();
  let finish!: (value: unknown) => void;
  vi.spyOn(store, "call").mockImplementation(async op => {
    if (op.op === "provider_account_list") return { accounts: [{ instance_id: "late", vendor: "vendor", models: ["small"] }] };
    if (op.op === "routing_simulate") return new Promise(resolve => { finish = resolve; });
    return {};
  });
  const pending = store.loadChatProvider();
  await vi.waitFor(() => expect(finish).toBeTypeOf("function"));
  store.stop();
  finish({ status: "selected", selected: { instance_id: "late", model: "small" } });
  await pending;
  expect(store.chatModel).toBeNull();
  expect(store.modelCatalog).toEqual([]);
});
