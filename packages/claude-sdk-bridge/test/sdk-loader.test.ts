import { afterEach, expect, it, vi } from "vitest";
import { loadInstalledSdk, SDK_PACKAGE } from "../src/sdk.js";

afterEach(() => {
  vi.doUnmock(SDK_PACKAGE);
  vi.doUnmock(SDK_PACKAGE + "/package.json");
  vi.resetModules();
});

it("loads the SDK and reads its version when package metadata is exported", async () => {
  vi.doMock(SDK_PACKAGE, () => ({ query: () => ["scripted message"] }));
  vi.doMock(SDK_PACKAGE + "/package.json", () => ({ default: { version: "1.2.3" } }));
  const { sdk, version } = await loadInstalledSdk();
  expect(version).toBe("1.2.3");
  expect(Reflect.apply(sdk.query, sdk, [])).toEqual(["scripted message"]);
});

it("keeps the default SDK export usable without package metadata", async () => {
  vi.doMock(SDK_PACKAGE, () => ({ query: undefined, default: { query: () => [] } }));
  vi.doMock(SDK_PACKAGE + "/package.json", () => { throw new Error("unexported"); });
  const { sdk, version } = await loadInstalledSdk();
  expect(version).toBeNull();
  expect(Reflect.apply(sdk.query, sdk, [])).toEqual([]);
});

it("reports a missing optional SDK", async () => {
  vi.doMock(SDK_PACKAGE, () => { throw new Error("unavailable"); });
  await expect(loadInstalledSdk()).rejects.toThrow("not installed");
});

it("leaves the version unknown when package metadata omits a version", async () => {
  vi.doMock(SDK_PACKAGE, () => ({ query: () => [] }));
  vi.doMock(SDK_PACKAGE + "/package.json", () => ({ default: {} }));
  expect((await loadInstalledSdk()).version).toBeNull();
});
