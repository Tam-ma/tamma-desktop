import { expect, it, vi } from "vitest";
import { DaemonStore } from "./daemon.svelte";
import { UsageStore } from "./usage.svelte";

function pending<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
const entry = (id: string, label: string) => ({ instance_id: id, projection: { account: label } });

it("preserves a newer probe when an older snapshot omits its account and removes it on the next snapshot", async () => {
  const daemon = new DaemonStore();
  const usage = new UsageStore(daemon, null);
  const snap = pending<unknown>();
  const request = vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if (!("op" in args)) return {};
    if (args.op.op === "quota_snapshot") return snap.promise;
    if (args.op.op === "quota_probe") return { account: entry("one", "Discovered") };
    return {};
  });
  const read = usage.refresh({ force: true });
  const duplicate = usage.refresh({ force: true });
  await usage.checkAccount("one");
  snap.resolve({ accounts: [] });
  await Promise.all([read, duplicate]);
  expect(request.mock.calls.filter(([, arg]) => "op" in arg && arg.op.op === "quota_snapshot")).toHaveLength(1);
  expect(usage.accounts.map(a => a.label)).toEqual(["Discovered"]);
  await usage.refresh({ force: true });
  expect(usage.accounts).toEqual([]);
});

it.each(["removed", "wrong account", "old error"])("ignores a late probe after a newer snapshot for %s", async reason => {
  const daemon = new DaemonStore();
  const usage = new UsageStore(daemon, null);
  const probe = pending<unknown>();
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if (!("op" in args)) return {};
    if (args.op.op === "quota_probe") return probe.promise;
    return { accounts: reason === "removed" ? [] : [entry("one", "Latest")] };
  });
  const read = usage.checkAccount("one");
  await usage.refresh({ force: true });
  if (reason === "old error") probe.reject("offline");
  else probe.resolve({ account: entry(reason === "removed" ? "one" : "other", "Obsolete") });
  await read;
  expect(usage.accounts.map(a => a.label)).toEqual(reason === "removed" ? [] : ["Latest"]);
  expect(usage.failures).toEqual({});
});

// BUG: a retry from the previous connection writes its result into the new connection's state.
it.fails("discards an old retry result after resetting account readings", async () => {
  const daemon = new DaemonStore();
  const usage = new UsageStore(daemon, null);
  const result = pending<unknown>();
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) =>
    "op" in args && args.op.op === "limits_try_again" ? result.promise : {});
  const old = usage.tryAgain("previous");
  usage.reset();
  result.resolve({ status: "back" });
  await old;
  expect(usage.tried).toEqual({});
});
