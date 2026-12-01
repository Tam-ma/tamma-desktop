/**
 * Pure logic for ProvidersSettingsPanel and ProviderModelsSection,
 * in the spirit of T3 Code's `ProviderSettingsPanel.logic.ts`.
 */
import { ALL_CLI_DRIVERS } from "./providerDriverMeta";
import type { ProviderInstance } from "./providerStatus";

export const INSTANCE_ID_PATTERN = /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$/;
export const MAX_CUSTOM_MODEL_LENGTH = 128;
export const MODEL_FILTER_THRESHOLD = 8;

export interface ProviderModelItem {
  readonly slug: string;
  readonly name: string;
  readonly isCustom: boolean;
}

export function validateInstanceId(id: string, existingIds: ReadonlySet<string>): string | null {
  const trimmed = id.trim();
  if (trimmed.length === 0) return "Instance ID is required.";
  if (trimmed.length > 64) return "Instance ID must be 64 characters or fewer.";
  if (!INSTANCE_ID_PATTERN.test(trimmed)) {
    return "Start with a letter or digit and use only letters, digits, '-' or '_'.";
  }
  const folded = trimmed.toLowerCase();
  for (const existing of existingIds) {
    if (existing.toLowerCase() === folded) {
      return `An instance named "${trimmed}" already exists.`;
    }
  }
  return null;
}

export function slugifySegment(raw: string): string {
  return raw
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 32);
}

/** Derives a collision-safe instance ID (e.g. `claude-work`, `codex-2`). */
export function deriveAvailableInstanceId(
  driver: string,
  label: string,
  defaultLabel: string,
  existingIds: ReadonlySet<string>,
): string {
  const basePrefix = driver === "claudeAgent" ? "claude" : driver.replace(/^acpRegistry:/, "").toLowerCase();
  const labelSlug = slugifySegment(label);
  const defaultSlug = slugifySegment(defaultLabel);
  const candidate =
    !labelSlug || labelSlug === defaultSlug || labelSlug === basePrefix
      ? basePrefix
      : labelSlug.startsWith(`${basePrefix}-`)
        ? labelSlug
        : `${basePrefix}-${labelSlug}`;

  const taken = new Set([...existingIds].map((id) => id.toLowerCase()));
  if (!taken.has(candidate)) return candidate;
  for (let n = 2; n < 1000; n++) {
    const next = `${candidate}-${n}`;
    if (!taken.has(next)) return next;
  }
  return `${candidate}-${Date.now()}`;
}

const DRIVER_ORDER = new Map<string, number>(ALL_CLI_DRIVERS.map((d, i) => [d.driverKind, i]));

export function sortProviderInstances(instances: readonly ProviderInstance[]): ProviderInstance[] {
  return [...instances].sort((a, b) => {
    const da = DRIVER_ORDER.get(a.driver) ?? 999;
    const db = DRIVER_ORDER.get(b.driver) ?? 999;
    if (da !== db) return da - db;
    return a.displayName.localeCompare(b.displayName) || a.instanceId.localeCompare(b.instanceId);
  });
}

export function resolveSelectedInstanceId(
  instances: readonly ProviderInstance[],
  selectedId: string | null,
): string | null {
  if (selectedId && instances.some((i) => i.instanceId === selectedId)) return selectedId;
  return instances[0]?.instanceId ?? null;
}

export function deriveModelsForDisplay(
  discovered: readonly string[],
  customModels: readonly string[],
): ProviderModelItem[] {
  const seen = new Set<string>();
  const builtIn: ProviderModelItem[] = [];
  for (const slug of discovered) {
    const clean = slug.trim();
    if (!clean || seen.has(clean)) continue;
    seen.add(clean);
    builtIn.push({ slug: clean, name: clean, isCustom: false });
  }
  const custom: ProviderModelItem[] = [];
  for (const slug of customModels) {
    const clean = slug.trim();
    if (!clean || seen.has(clean)) continue;
    seen.add(clean);
    custom.push({ slug: clean, name: clean, isCustom: true });
  }
  return [...builtIn, ...custom];
}

export function groupModelsForDisplay(
  models: readonly ProviderModelItem[],
  options: {
    readonly favoriteModels: ReadonlySet<string>;
    readonly hiddenModels: ReadonlySet<string>;
    readonly modelOrder: readonly string[];
  },
): ProviderModelItem[] {
  const orderIndex = new Map<string, number>(options.modelOrder.map((slug, idx) => [slug, idx]));
  const ordered = [...models].sort((a, b) => {
    const ia = orderIndex.get(a.slug);
    const ib = orderIndex.get(b.slug);
    if (ia !== undefined && ib !== undefined) return ia - ib;
    if (ia !== undefined) return -1;
    if (ib !== undefined) return 1;
    return 0;
  });
  const isHidden = (m: ProviderModelItem) => !m.isCustom && options.hiddenModels.has(m.slug);
  return [
    ...ordered.filter((m) => options.favoriteModels.has(m.slug)),
    ...ordered.filter((m) => !options.favoriteModels.has(m.slug) && !isHidden(m)),
    ...ordered.filter((m) => !options.favoriteModels.has(m.slug) && isHidden(m)),
  ];
}

export function nextHiddenModelsForBulkToggle(
  models: readonly ProviderModelItem[],
  hiddenModels: readonly string[],
): string[] {
  const builtInSlugs = models.filter((m) => !m.isCustom).map((m) => m.slug);
  const builtInSet = new Set(builtInSlugs);
  const allHidden = builtInSlugs.length > 0 && builtInSlugs.every((slug) => hiddenModels.includes(slug));
  if (allHidden) {
    return hiddenModels.filter((slug) => !builtInSet.has(slug));
  }
  return [...new Set([...hiddenModels, ...builtInSlugs])];
}

export function modelGroupOf(
  model: ProviderModelItem,
  favoriteSet: ReadonlySet<string>,
  hiddenSet: ReadonlySet<string>,
): "favorite" | "visible" | "hidden" {
  if (favoriteSet.has(model.slug)) return "favorite";
  if (!model.isCustom && hiddenSet.has(model.slug)) return "hidden";
  return "visible";
}

export function moveModelInGroup(
  displayModels: readonly ProviderModelItem[],
  slug: string,
  direction: -1 | 1,
  favoriteSet: ReadonlySet<string>,
  hiddenSet: ReadonlySet<string>,
): string[] | null {
  const index = displayModels.findIndex((m) => m.slug === slug);
  const nextIndex = index + direction;
  if (index < 0 || nextIndex < 0 || nextIndex >= displayModels.length) return null;
  if (
    modelGroupOf(displayModels[index]!, favoriteSet, hiddenSet) !==
    modelGroupOf(displayModels[nextIndex]!, favoriteSet, hiddenSet)
  ) {
    return null;
  }
  const next = displayModels.map((m) => m.slug);
  [next[index], next[nextIndex]] = [next[nextIndex]!, next[index]!];
  return next;
}

export function validateCustomModelSlug(
  raw: string,
  builtInSlugs: readonly string[],
  customSlugs: readonly string[],
): { readonly ok: true; readonly slug: string } | { readonly ok: false; readonly error: string } {
  const slug = raw.trim();
  if (!slug) return { ok: false, error: "Enter a model slug." };
  if (slug.length > MAX_CUSTOM_MODEL_LENGTH) {
    return { ok: false, error: `Model slugs must be ${MAX_CUSTOM_MODEL_LENGTH} characters or less.` };
  }
  if (/\s/.test(slug)) return { ok: false, error: "Model slugs cannot contain spaces." };
  if (builtInSlugs.includes(slug)) return { ok: false, error: "That model is already listed." };
  if (customSlugs.includes(slug)) return { ok: false, error: "That custom model is already saved." };
  return { ok: true, slug };
}
