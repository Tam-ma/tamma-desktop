/**
 * Local settings store for Providers settings (persisted in `localStorage` under
 * `tamma.desktop.providers.v1`, matching `UiStore` in `stores/ui.svelte.ts`) and real
 * CLI detection bridge (via `tammad`'s `provider.detect` or Tauri's `detect_provider`).
 *
 * Never stores secrets or API keys. Never seeds fake/demo provider instances.
 */
import { invoke, isTauri } from "@tauri-apps/api/core";
import { daemon } from "../../../stores/daemon.svelte";
import {
  normalizeAccentColor,
  normalizeDetection,
  normalizeProviderInstance,
  type ProviderDetection,
  type ProviderInstance,
} from "./providerStatus";

export interface NormalFolder {
  readonly folder: string;
  /** Session variable that redirects it, e.g. XDG_CONFIG_HOME. */
  readonly source: string | null;
}

/** Reads the backend's `normal_folders` map. */
export function parseNormalFolders(raw: unknown): Record<string, NormalFolder> {
  const out: Record<string, NormalFolder> = {};
  if (!raw || typeof raw !== "object") return out;
  for (const [driver, value] of Object.entries(raw as Record<string, unknown>)) {
    const v = value as { folder?: unknown; source?: unknown } | null;
    if (v && typeof v.folder === "string") {
      out[driver] = { folder: v.folder, source: typeof v.source === "string" ? v.source : null };
    }
  }
  return out;
}

export const PROVIDERS_STORAGE_KEY = "tamma.desktop.providers.v1";

export interface InstanceModelPrefs {
  hiddenModels: string[];
  favoriteModels: string[];
  modelOrder: string[];
  customModels: string[];
}

export interface PersistedProvidersSettings {
  instances: ProviderInstance[];
  modelPrefs: Record<string, InstanceModelPrefs>;
}

const EMPTY_MODEL_PREFS: InstanceModelPrefs = {
  hiddenModels: [],
  favoriteModels: [],
  modelOrder: [],
  customModels: [],
};

function safeStorage(): Storage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

function stringList(raw: unknown): string[] {
  if (!Array.isArray(raw)) return [];
  const seen = new Set<string>();
  const out: string[] = [];
  for (const item of raw) {
    if (typeof item !== "string") continue;
    const trimmed = item.trim();
    if (!trimmed || seen.has(trimmed)) continue;
    seen.add(trimmed);
    out.push(trimmed);
  }
  return out;
}

function sanitizeStored(raw: unknown): PersistedProvidersSettings {
  const empty: PersistedProvidersSettings = { instances: [], modelPrefs: {} };
  if (typeof raw !== "object" || raw === null) return empty;
  const r = raw as Record<string, unknown>;
  const rawInstances = Array.isArray(r["instances"]) ? r["instances"] : [];
  const instances: ProviderInstance[] = [];
  const seenIds = new Set<string>();
  for (const entry of rawInstances) {
    if (typeof entry !== "object" || entry === null) continue;
    const e = entry as Record<string, unknown>;
    const normalized = normalizeProviderInstance({
      instance_id: e["instanceId"] ?? e["instance_id"],
      driver: e["driver"],
      display_name: e["displayName"] ?? e["display_name"],
      profile_env: e["profileEnvVar"] ?? e["profile_env"],
      account_home: e["accountHome"] ?? e["account_home"],
      account_folder: e["accountFolder"] ?? e["account_folder"],
      account_folder_source: e["accountFolderSource"] ?? e["account_folder_source"],
      account: e["account"],
      plan: e["plan"],
      enabled: e["enabled"],
      accent_color: e["accentColor"] ?? e["accent_color"],
      binary_path: e["binaryPath"] ?? e["binary_path"],
      models: e["models"],
      default_model: e["defaultModel"],
      catalog_builtin: e["catalogBuiltin"],
      discovered_at_ms: e["discoveredAtMs"],
      discovery_error: e["discoveryError"],
      custom_models: e["customModels"],
      state: e["state"],
      generation: e["generation"],
    });
    if (normalized && !seenIds.has(normalized.instanceId.toLowerCase())) {
      seenIds.add(normalized.instanceId.toLowerCase());
      instances.push(normalized);
    }
  }

  const modelPrefs: Record<string, InstanceModelPrefs> = {};
  if (typeof r["modelPrefs"] === "object" && r["modelPrefs"] !== null && !Array.isArray(r["modelPrefs"])) {
    for (const [id, val] of Object.entries(r["modelPrefs"] as Record<string, unknown>)) {
      if (typeof val !== "object" || val === null) continue;
      const v = val as Record<string, unknown>;
      modelPrefs[id] = {
        hiddenModels: stringList(v["hiddenModels"]),
        favoriteModels: stringList(v["favoriteModels"]),
        modelOrder: stringList(v["modelOrder"]),
        customModels: stringList(v["customModels"]),
      };
    }
  }
  return { instances, modelPrefs };
}

export class ProviderSettingsStore {
  instances = $state<ProviderInstance[]>([]);
  modelPrefs = $state<Record<string, InstanceModelPrefs>>({});
  detectionsByInstance = $state<Record<string, ProviderDetection>>({});
  detectionsByDriver = $state<Record<string, ProviderDetection>>({});
  /** Each tool's Normal sign-in folder as the backend resolves it (never persisted). */
  normalFolders = $state<Record<string, NormalFolder>>({});

  constructor(private readonly storage: Storage | null = safeStorage()) {
    this.load();
  }

  load(): void {
    try {
      const raw = this.storage?.getItem(PROVIDERS_STORAGE_KEY);
      if (!raw) {
        this.instances = [];
        this.modelPrefs = {};
        return;
      }
      const parsed = sanitizeStored(JSON.parse(raw));
      this.instances = parsed.instances;
      this.modelPrefs = parsed.modelPrefs;
    } catch {
      this.instances = [];
      this.modelPrefs = {};
    }
  }

  save(): void {
    try {
      const payload: PersistedProvidersSettings = {
        // The account's variables always come fresh from Tamma; they are not kept here.
        instances: this.instances.map(({ environment: _environment, ...i }) => ({
          ...i,
          accentColor: normalizeAccentColor(i.accentColor),
        })),
        modelPrefs: this.modelPrefs,
      };
      this.storage?.setItem(PROVIDERS_STORAGE_KEY, JSON.stringify(payload));
    } catch {
      // Best-effort local persistence.
    }
  }

  replaceInstancesFromDaemon(daemonInstances: readonly ProviderInstance[]): void {
    this.instances = [...daemonInstances];
    this.save();
  }

  upsertInstance(instance: ProviderInstance): void {
    const idx = this.instances.findIndex((i) => i.instanceId.toLowerCase() === instance.instanceId.toLowerCase());
    if (idx >= 0) {
      const next = [...this.instances];
      next[idx] = instance;
      this.instances = next;
    } else {
      this.instances = [...this.instances, instance];
    }
    this.save();
  }

  removeInstanceLocal(instanceId: string): void {
    this.instances = this.instances.filter((i) => i.instanceId !== instanceId);
    const nextPrefs = { ...this.modelPrefs };
    delete nextPrefs[instanceId];
    this.modelPrefs = nextPrefs;
    const nextDet = { ...this.detectionsByInstance };
    delete nextDet[instanceId];
    this.detectionsByInstance = nextDet;
    this.save();
  }

  prefsFor(instanceId: string): InstanceModelPrefs {
    return this.modelPrefs[instanceId] ?? EMPTY_MODEL_PREFS;
  }

  updateModelPrefs(instanceId: string, patch: Partial<InstanceModelPrefs>): void {
    const current = this.prefsFor(instanceId);
    this.modelPrefs = {
      ...this.modelPrefs,
      [instanceId]: {
        hiddenModels: patch.hiddenModels ? [...patch.hiddenModels] : [...current.hiddenModels],
        favoriteModels: patch.favoriteModels ? [...patch.favoriteModels] : [...current.favoriteModels],
        modelOrder: patch.modelOrder ? [...patch.modelOrder] : [...current.modelOrder],
        customModels: patch.customModels ? [...patch.customModels] : [...current.customModels],
      },
    };
    this.save();
  }

  setInstanceDetection(instanceId: string, det: ProviderDetection): void {
    this.detectionsByInstance = { ...this.detectionsByInstance, [instanceId]: det };
  }

  setDriverDetection(driver: string, det: ProviderDetection): void {
    this.detectionsByDriver = { ...this.detectionsByDriver, [driver]: det };
  }
}

export const providerSettingsStore = new ProviderSettingsStore();

/**
 * Runs real CLI detection via `tammad` (`provider_detect`) when connected, or directly through
 * the Tauri native host (`detect_provider`) when probing a driver before daemon attachment.
 * Never returns fabricated/demo detection results.
 *
 * A probe that can't run returns null, unless `strict` is set: then it throws, so a caller that
 * must tell "the check failed" from "not found" (detection after **Install**) can say so.
 */
export async function probeProviderCli(options: {
  readonly instanceId?: string | undefined;
  readonly driver?: string | undefined;
  readonly binary?: string | null | undefined;
  readonly daemonOnline: boolean;
  readonly strict?: boolean;
}): Promise<ProviderDetection | null> {
  const binary = options.binary?.trim() || undefined;
  let failure: unknown = null;
  if (options.daemonOnline) {
    try {
      const raw = await daemon.request("daemon_call", {
        op: {
          op: "provider_detect",
          ...(options.instanceId ? { instance_id: options.instanceId } : {}),
          ...(options.driver ? { driver: options.driver } : {}),
          ...(binary ? { binary } : {}),
        },
      });
      const det = normalizeDetection(raw);
      if (det) return det;
      failure = new Error("Tamma's check returned an answer it couldn't read.");
    } catch (e) {
      // Fall through to Tauri host probe if probing by driver.
      failure = e;
    }
  }

  if (!options.instanceId && options.driver && !options.driver.startsWith("acpRegistry:") && isTauri()) {
    try {
      const raw = await invoke<unknown>("detect_provider", {
        driver: options.driver,
        binary: binary ?? null,
      });
      const det = normalizeDetection(raw);
      if (det || !options.strict) return det;
      failure = new Error("Tamma's check returned an answer it couldn't read.");
    } catch (e) {
      if (!options.strict) return null;
      failure = e;
    }
  }

  if (options.strict) throw failure ?? new Error("Tamma isn't connected, so it can't check.");
  return null;
}

/** Probes multiple CLI drivers in parallel through Tauri or `tammad`. */
export async function probeAllDrivers(
  drivers: readonly string[],
  daemonOnline: boolean,
): Promise<ProviderDetection[]> {
  if (isTauri() && !daemonOnline) {
    try {
      const raw = await invoke<unknown[]>("detect_providers", { drivers: [...drivers] });
      return Array.isArray(raw)
        ? raw.map(normalizeDetection).filter((x): x is ProviderDetection => x !== null)
        : [];
    } catch {
      return [];
    }
  }
  const results = await Promise.all(
    drivers.map((driver) => probeProviderCli({ driver, daemonOnline })),
  );
  return results.filter((x): x is ProviderDetection => x !== null);
}
