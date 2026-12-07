import { afterEach, expect, it, vi } from "vitest";
import { demoSnapshot } from "../../test/fixtures/demo-data";
import { DaemonStore } from "./daemon.svelte";
import { UsageStore } from "./usage.svelte";

afterEach(() => vi.unstubAllGlobals());

it("reconciles the first probe with projected accounts before the first complete snapshot", async () => {
  const daemon = new DaemonStore();
  const base = demoSnapshot(0).accounts[0]!;
  daemon.state.accounts = ["first", "other"].map(id => ({ ...base, id, account: id, live: { pct: null, resetsAt: null, observedAt: null } }));
  const usage = new UsageStore(daemon, null);
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if (!("op" in args)) throw new Error("Unexpected request");
    const row = { instance_id: "first", projection: { account: "Read from daemon" } };
    if (args.op.op === "quota_probe") return { usage: row };
    return args.op.op === "quota_snapshot" ? { accounts: [row] } : {};
  });
  await usage.checkAccount("first");
  expect(usage.accounts.map(a => a.label)).toEqual(["Read from daemon", "other"]);
  await usage.refresh({ force: true });
  expect(usage.accounts.map(a => a.label)).toEqual(["Read from daemon"]);
});

it("preserves a newer probe failure while applying an earlier successful snapshot", async () => {
  const daemon = new DaemonStore();
  const usage = new UsageStore(daemon, null);
  let publish!: (value: unknown) => void;
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if (!("op" in args)) return {};
    if (args.op.op === "quota_snapshot") return new Promise(resolve => { publish = resolve; });
    if (args.op.op === "quota_probe") throw new Error("Probe offline");
    return {};
  });
  const initial = usage.refresh({ force: true });
  await usage.checkAccount("one");
  publish({ accounts: [{ instance_id: "one", projection: { account: "Previously known" } }] });
  await initial;
  expect(usage.accounts.map(a => a.label)).toEqual(["Previously known"]);
  expect(usage.failures["one"]).toBeGreaterThan(0);
});

it("exposes a string snapshot error without browser storage", async () => {
  vi.stubGlobal("localStorage", undefined);
  const daemon = new DaemonStore();
  vi.spyOn(daemon, "request").mockRejectedValue("Snapshot offline");
  const usage = new UsageStore(daemon);
  await usage.refresh({ force: true });
  expect(usage.error).toBe("Snapshot offline");
  expect(usage.accounts).toEqual([]);
  expect(usage.overrides).toEqual({});
});

it("redeems an account-wide credit and publishes the remaining account balance", async () => {
  const daemon = new DaemonStore();
  const usage = new UsageStore(daemon, null);
  let credits = [{ id: "shared", label: "Shared credit" }];
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if (!("op" in args)) throw new Error("Unexpected request");
    const op = args.op;
    if (op.op === "quota_redeem") {
      if (op.instance_id !== "one" || op.credit_id !== "shared" || "window_id" in op) throw new Error("Wrong credit scope");
      credits = [];
    }
    if (op.op === "quota_snapshot") return { accounts: [{ instance_id: "one", reset_credits: credits }] };
    return {};
  });
  await usage.refresh({ force: true });
  expect(usage.accounts[0]?.credits).toHaveLength(1);
  await usage.redeem("one", "shared", null);
  expect(usage.accounts[0]?.credits).toEqual([]);
});
