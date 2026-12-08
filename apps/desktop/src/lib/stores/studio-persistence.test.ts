import { expect, it, vi } from "vitest";
import { cloneConfig, DEFAULT_CONFIG, TASK_KINDS } from "../config/studio";
import { DaemonStore } from "./daemon.svelte";

it("projects the effective automatic order for every role, skipping unknown choices and repeated accounts", async () => {
  const store = new DaemonStore();
  vi.spyOn(store, "call").mockImplementation(async op => {
    switch (op.op) {
      case "config_resolve": return { studio: DEFAULT_CONFIG, generation: 3 };
      case "governance_dial_get": return { value: 75 };
      case "config_provenance": return { winning_layer: "builtin" };
      case "provider_account_list": return { accounts: ["one", "two"].map(instance_id => ({ instance_id, vendor: "example", models: ["small"] })) };
      case "routing_order_get": return { automatic: true, chain: { entries: ["two", "missing", "one", "two"].map(instance_id => ({ instance_id, model: "small" })),
        policy: { preemptive_threshold_pct: 88 } } };
      default: return {};
    }
  });
  await store.loadStudio();
  expect(store.state.config.preset).toBe("custom");
  expect(store.state.config.switching.failoverAtPct).toBe(88);
  for (const role of TASK_KINDS) expect(store.state.config.tasks[role]).toEqual(["example/small#two", "example/small#one"]);
  expect(store.choices.map(c => c.instance_id)).toEqual(["one", "two"]);
});

it("maps daemon validation diagnostics to the original editor lines without writing", async () => {
  const store = new DaemonStore();
  const call = vi.spyOn(store, "call").mockResolvedValue({ valid: false, diagnostics: [
    { path: "config.studio.switching.failoverAtPct", message: "Threshold rejected", line: 90 },
    { path: "config.unknown", message: "Unknown", line: 9 }, { path: "other", message: "No location" },
  ] });
  await expect(store.applyConfig(cloneConfig(DEFAULT_CONFIG), 4, "[switching]\n# comment\nfailover_at_pct = 80"))
    .rejects.toThrow("L3 switching.failover_at_pct: Threshold rejected\nL9 unknown: Unknown\nother: No location");
  expect(call.mock.calls.map(([op]) => op.op)).toEqual(["config_validate"]);
  expect(store.state.config).toEqual(DEFAULT_CONFIG);
});

it("reports which settings reached the daemon before a later save failed", async () => {
  const store = new DaemonStore();
  const config = cloneConfig(DEFAULT_CONFIG);
  config.switching.failoverAtPct = 99;
  store.state.autonomy = config.autonomy;
  let persistedThreshold: number | undefined;
  vi.spyOn(store, "call").mockImplementation(async op => {
    switch (op.op) {
      case "config_validate": return { valid: true };
      case "config_resolve": return { generation: 0 };
      case "routing_switching_set":
        if (op.expected_revision !== 5) throw new Error("Stale revision");
        persistedThreshold = op.threshold;
        return {};
      case "config_set_local": throw new Error("Write refused");
      default: throw new Error("Unexpected settings operation");
    }
  });
  await expect(store.applyConfig(config, 5, "")).rejects.toThrow("Saved Switching settings. Could not finish applying settings. Write refused");
  expect(persistedThreshold).toBe(99);
  expect(store.state.config.switching.failoverAtPct).toBe(DEFAULT_CONFIG.switching.failoverAtPct);
});

it("rolls back only the rejected optimistic chat echo while a second send completes", async () => {
  const store = new DaemonStore();
  store.state.activeProjectId = "project";
  let reject!: (reason: Error) => void;
  vi.spyOn(store, "request").mockImplementationOnce(() => new Promise((_resolve, no) => { reject = no; }))
    .mockResolvedValueOnce({ reply: "Accepted" });
  const failed = store.sendOrc("First", "id-1");
  const next = store.sendOrc("Second", "id-2");
  expect(store.state.threads["project"]?.map(x => x.id)).toEqual(["id-1", "id-2"]);
  reject(new Error("Not submitted"));
  await expect(failed).rejects.toThrow("Not submitted");
  await expect(next).resolves.toBe("Accepted");
  expect(store.state.threads["project"]?.map(x => x.id)).toEqual(["id-2"]);
});
