import { expect, it } from "vitest";
import { getProviderStatusKey, getProviderSummary, normalizeDetection } from "./providerStatus";

const instance = { driver: "codex", enabled: true };
it.each([
  [{ auth_state: "authenticated", auth_method: "device" }, "ready", "Signed in · device", null],
  [{ auth_state: "authenticated" }, "ready", "Signed in", null],
  [{ auth_state: "not_needed" }, "ready", "Installed · Sign-in unchecked", null],
  [{ auth_state: "unknown", auth_detail: "No local probe" }, "neutral", "Installed · Sign-in unchecked", "No local probe"],
  [{ auth_state: "required", auth_detail: "Session expired" }, "warning", "Not signed in", "Session expired"],
  [{ installed: false, auth_detail: "Permission denied" }, "error", "Not found", "Permission denied"],
] as const)("shows the account status and its detail from the same detection response, case %#", (reported, key, headline, detail) => {
  const detection = normalizeDetection({ driver: instance.driver, installed: true, ...reported })!;
  expect(getProviderStatusKey(instance, detection)).toBe(key);
  expect(getProviderSummary(instance, detection)).toEqual({ headline, detail });
});
