import { afterEach, expect, it, vi } from "vitest";
import {
  DECISION_MODES,
  DECISION_POINT_IDS,
  DEFAULT_DEADLINE_MS,
  DEFAULT_RETRY_BUDGET,
  FAST_DECISIONS_CONSENT_VERSION,
  defaultPointPolicy,
  extractFastDecisionSettings,
  hasCalibratedThresholds,
  normalizeKeyStorePlatform,
  toPointPolicyWire,
} from "./fast-decisions";

afterEach(() => vi.unstubAllGlobals());

it.each([
  [" Darwin ", "", "macos"],
  ["Mac", "", "macos"],
  ["macOS", "", "macos"],
  ["WIN32", "", "windows"],
  ["win64", "", "windows"],
  ["windows", "", "windows"],
  ["Linux", "Windows", "linux"],
  [undefined, "Darwin", "macos"],
  [null, "Win64", "windows"],
  ["other", "X11", "linux"],
] as const)("uses the host or browser platform (%s, %s)", (host, ua, expected) => {
  expect(normalizeKeyStorePlatform(host, ua)).toBe(expected);
});

it("provides a platform fallback even before a browser exists", () => {
  vi.stubGlobal("navigator", undefined);
  expect(normalizeKeyStorePlatform(null)).toBe("linux");
});

it.each(DECISION_MODES)(
  "round-trips %s for every catalog point without copying another role's configuration",
  (mode) => {
    const role_models = {
      " reviewer ": { small: " mini ", large: " max " },
      " ": { small: "mini", large: "max" },
      missing: {},
      invalidLarge: { small: "mini", large: 5 },
      invalidSmall: { small: false, large: "max" },
    };
    const policy = {
      mode,
      thresholds: { min: 0, max: 1, "": 0.5, negative: -1, high: 2, text: "0.5", nan: NaN },
      deadline_ms: 22.8,
      retry_budget: 0,
      role_models,
    };
    const points = Object.fromEntries(DECISION_POINT_IDS.map((id) => [id, policy]));
    const settings = extractFastDecisionSettings({
      value: {
        decisions: {
          ...points,
          consent: true,
          consent_version: FAST_DECISIONS_CONSENT_VERSION,
          act_enabled: true,
          context_mode: "abstract",
        },
      },
      generation: 0,
    });
    expect(settings).toMatchObject({
      generation: 0,
      consent: true,
      consentOutdated: false,
      actEnabled: true,
      contextMode: "abstract",
    });
    for (const id of DECISION_POINT_IDS) {
      expect(toPointPolicyWire(id, settings.points[id])).toEqual({
        mode,
        thresholds: { min: 0, max: 1 },
        deadline_ms: 23,
        retry_budget: 0,
        ...(id === "P3" ? { role_models: { reviewer: { small: "mini", large: "max" } } } : {}),
      });
    }
  },
);

it.each([
  null,
  [],
  { value: null },
  {
    generation: Infinity,
    decisions: { P3: { mode: "future", deadline_ms: NaN, retry_budget: Infinity, role_models: [] } },
  },
])("defaults safely on malformed or legacy settings", (raw) => {
  const settings = extractFastDecisionSettings(raw);
  expect(settings.generation).toBeNull();
  expect(settings.consent).toBe(false);
  for (const id of DECISION_POINT_IDS) expect(settings.points[id]).toEqual(defaultPointPolicy());
});

it.each([
  [-1, -1],
  [0, 256],
  [Infinity, NaN],
])("replaces unusable deadline %s and retry budget %s", (deadline_ms, retry_budget) => {
  const settings = extractFastDecisionSettings({
    decisions: { P1: { deadline_ms, retry_budget }, consent: true, consent_version: 1 },
  });
  expect(settings.consentOutdated).toBe(true);
  expect(settings.points.P1).toMatchObject({
    deadline_ms: DEFAULT_DEADLINE_MS,
    retry_budget: DEFAULT_RETRY_BUDGET,
  });
});

it("serializes only actionable thresholds and complete model pairs when edits have not been saved", () => {
  const policy = {
    ...defaultPointPolicy(),
    role_models: {
      " ": { small: "one", large: "two" },
      noSmall: { small: " ", large: "two" },
      noLarge: { small: "one", large: "" },
    },
    deadline_ms: 0,
    retry_budget: 900,
    thresholds: { "": 0.4, infinite: Infinity, negative: -0.01, over: 1.01, selected: 1 },
  };
  expect(hasCalibratedThresholds(policy)).toBe(false);
  expect(toPointPolicyWire("P3", policy)).toEqual({
    deadline_ms: DEFAULT_DEADLINE_MS,
    retry_budget: 255,
    mode: "off",
    thresholds: { selected: 1 },
  });
});

it.each([{}, { noul_certainty: 0.75 }, ...[-0.1, Infinity, 1.01, NaN].map((value) => ({ action: value }))])(
  "keeps Act gated without calibrated action thresholds",
  (thresholds) => {
    expect(
      hasCalibratedThresholds({
        ...defaultPointPolicy(),
        thresholds: { ...thresholds } as Record<string, number>,
      }),
    ).toBe(false);
  },
);

it("uses the browser platform when the host has not replied", () => {
  vi.stubGlobal("navigator", { userAgent: "Windows" });
  expect(normalizeKeyStorePlatform(undefined)).toBe("windows");
});

it("serializes an older policy without a retry budget using the catalog default", () => {
  const legacy = defaultPointPolicy();
  Reflect.deleteProperty(legacy, "retry_budget");
  expect(toPointPolicyWire("P1", legacy).retry_budget).toBe(DEFAULT_RETRY_BUDGET);
});
