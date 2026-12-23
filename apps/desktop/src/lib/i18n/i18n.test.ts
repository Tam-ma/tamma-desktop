import { afterEach, describe, expect, it } from "vitest";
import { ANNOUNCE_FAMILIES, VERBOSITIES } from "../a11y/announcer.svelte";
import { lawhLang } from "../lawh/frame";
import { ar } from "./catalog.ar";
import { en, type MessageKey } from "./catalog.en";
import { CATALOGS, directionOf, format, I18nStore, i18n, LOCALE_STORAGE_KEY, LOCALES, placeholders } from "./i18n.svelte";

// These newly introduced keys use the approved English copy in the experimental locale.
// The automation tutorial (`tutorial.*`) ships in English first; see the regex below.
const englishFallback = new Set([
  "tammaAi.requestLength",
  "tammaAi.sent.intro",
  "tammaAi.sent.request",
  "tammaAi.sent.results",
  "tammaAi.sent.fingerprints",
  "tammaAi.sent.steps",
  "tammaAi.sent.ids",
  "tammaAi.sent.times",
  "tammaAi.sent.version",
  "tammaAi.sent.device",
  "tammaAi.sent.never",
  "tammaAi.acceptSend",
  "tammaAi.planLabel",
  "tammaAi.issueToPr",
  "tammaAi.bugfix",
  "tammaAi.parallel",
  "fastDecisions.title",
  "fastDecisions.badge",
  "fastDecisions.summary",
  "fastDecisions.key.store.macos",
  "fastDecisions.key.store.windows",
  "fastDecisions.key.store.linux",
  "fastDecisions.key.saved.macos",
  "fastDecisions.key.saved.windows",
  "fastDecisions.key.saved.linux",
  "fastDecisions.key.endingIn",
  "fastDecisions.key.save",
  "fastDecisions.key.saving",
  "fastDecisions.key.replace",
  "fastDecisions.key.remove",
  "fastDecisions.key.removing",
  "fastDecisions.key.removeConfirm",
  "fastDecisions.key.removeConfirmAction",
  "fastDecisions.key.cancel",
  "fastDecisions.key.check",
  "fastDecisions.key.checking",
  "fastDecisions.key.valid",
  "fastDecisions.key.rejected",
  "fastDecisions.key.rateLimited",
  "fastDecisions.key.unreachable",
  "fastDecisions.key.missing",
  "fastDecisions.key.getKey",
  "fastDecisions.key.removed",
  "fastDecisions.key.notSaved",
  "fastDecisions.key.enterFirst",
  "fastDecisions.key.saveError",
  "fastDecisions.key.removeError",
  "fastDecisions.key.checkError",
  "fastDecisions.act.title",
  "fastDecisions.act.description",
  "fastDecisions.act.requiresSetup",
  "fastDecisions.act.enabledStatus",
  "fastDecisions.act.disabledStatus",
  "fastDecisions.act.saveError",
  "fastDecisions.sharedDecisionsLabel",
  "visualVerify.stageTitle",
  "visualVerify.passed",
  "visualVerify.failed",
  "visualVerify.skipped",
  "visualVerify.skippedWithReason",
  "visualVerify.blockedCompletion",
  "peer.fromProjectOnComputer",
  "peer.toProjectOnComputer",
  "peer.waitingForComputer",
  "peer.status.pendingApproval",
  "peer.status.sent",
  "peer.status.delivered",
  "peer.status.replied",
  "peer.status.timedOut",
  "peer.status.rejected",
]);

const keys = Object.keys(en) as MessageKey[];
/** Keys whose whole value is the product name "Tamma AI" (kept in Latin script in Arabic). */
const PRODUCT_NAME_KEYS = new Set<string>(["chat.assistant", "tammaAi.title", "tammaAi.paid", "tammaAi.pill.paid", "tammaAi.engine.name.lite", "role.orchestrator", "roleInline.orchestrator", "storage.kind.tamma_ai"]);

describe("EN / AR catalog parity (D6-6)", () => {
  afterEach(() => {
    i18n.setExperimental([]);
    i18n.setLocale("en");
    localStorage.clear();
  });

  it("both catalogs define exactly the same keys", () => {
    expect(Object.keys(ar).sort()).toEqual(keys.slice().sort());
    for (const l of LOCALES) expect(Object.keys(CATALOGS[l]).length).toBe(keys.length);
  });

  it("every key carries the same placeholders in every locale", () => {
    const drift = keys.filter((k) => placeholders(en[k]).sort().join(",") !== placeholders(ar[k]).sort().join(","));
    expect(drift).toEqual([]);
  });

  it("only quiet announcement templates may be empty, and never for decisions, escalations or errors", () => {
    const empty = keys.filter((k) => en[k] === "" || ar[k] === "");
    expect(empty.every((k) => k.startsWith("announce.") && k.endsWith(".quiet"))).toBe(true);
    for (const f of ["decision", "escalation", "error"] as const) {
      expect(en[`announce.${f}.quiet`]).not.toBe("");
      expect(ar[`announce.${f}.quiet`]).not.toBe("");
    }
  });

  it("has a template for every announce family × verbosity", () => {
    for (const f of ANNOUNCE_FAMILIES) for (const v of VERBOSITIES) expect(keys).toContain(`announce.${f}.${v}`);
  });

  it("Arabic strings are actually translated (not English copies), product names aside", () => {
    const copied = keys.filter((k) => en[k] !== "" && en[k] === ar[k] && /[a-z]{4,}/.test(format(en[k], Object.fromEntries(placeholders(en[k]).map((p) => [p, ""])))) && !/^connectors\.kind\.|^prefs\.lang\.|^tutorial\.|^view\.tutorial\.|^palette\.tutorial$/.test(k) && !PRODUCT_NAME_KEYS.has(k) && !englishFallback.has(k));
    expect(copied).toEqual([]);
  });

  it("interpolates linearly and leaves unknown placeholders visible", () => {
    expect(format("Autonomy dial {value}", { value: 82 })).toBe("Autonomy dial 82");
    expect(format("{a} and {missing}", { a: "x" })).toBe("x and {missing}");
    expect(format("{".repeat(10_000))).toHaveLength(10_000);
  });

  it("hides Arabic and coerces a saved ar locale to English/LTR when the experimental flag is off", () => {
    localStorage.setItem(LOCALE_STORAGE_KEY, "ar");
    const store = new I18nStore(localStorage, []);
    expect(store.arabicEnabled).toBe(false);
    expect(store.availableLocales).toEqual(["en"]);
    expect(store.locale).toBe("en");
    expect(document.documentElement.dir).toBe("ltr");
    expect(document.documentElement.lang).toBe("en");
    store.setLocale("ar");
    expect(store.locale).toBe("en");
    expect(document.documentElement.dir).toBe("ltr");
  });

  it("switches direction and lang on <html> live and persists the choice when arabic experimental flag is on", () => {
    const store = new I18nStore(localStorage, ["arabic"]);
    expect(store.arabicEnabled).toBe(true);
    expect(store.availableLocales).toEqual(["en", "ar"]);
    store.setLocale("ar");
    expect(document.documentElement.dir).toBe("rtl");
    expect(document.documentElement.lang).toBe("ar");
    expect(store.t("decision.lock")).toBe(ar["decision.lock"]);
    expect(localStorage.getItem(LOCALE_STORAGE_KEY)).toBe("ar");
    expect(lawhLang(store.locale)).toBe("ar");
    store.setLocale("en");
    expect(document.documentElement.dir).toBe("ltr");
    expect(document.documentElement.lang).toBe("en");
    expect(directionOf("ar")).toBe("rtl");
  });
});
