/**
 * Per-account action level settings (v2 matrix `[overrides]`), including per-action `min_level`
 * floors such as `orc.resolve.ambiguity` (`level = 101`, `min_level = 100`: only `Always ask`
 * or `100` / Full Auto — never below 100).
 */

export const ALWAYS_ASK_LEVEL = 101;
export const FULL_AUTO_LEVEL = 100;
export const ALWAYS_ASK_WARNING_ACK = "always-ask-warning/1";
export const RESOLVE_AMBIGUITY_ACTION_ID = "orc.resolve.ambiguity";

export interface ActionLevelChoice {
  value: number;
  label: string;
}

export interface ActionOverrideEntry {
  level: number;
  shippedLevel: number;
  minLevel: number | null;
}

/**
 * Lowest level an account setting may assign to an action.
 * Locked actions stay at 101; actions with `minLevel` cannot go below it; others start at 1.
 */
export function minAllowedLevel(action: { minLevel?: number | null; locked?: boolean }): number {
  if (action.locked) return ALWAYS_ASK_LEVEL;
  const ml = action.minLevel;
  if (typeof ml === "number" && Number.isInteger(ml)) {
    return Math.min(ALWAYS_ASK_LEVEL, Math.max(1, ml));
  }
  return 1;
}

/**
 * Resolves the effective level for an action, clamping any stored value below its floor up to
 * `minAllowedLevel` (and keeping locked actions at 101).
 */
export function effectiveActionLevel(
  storedLevel: number | null | undefined,
  action: { shippedLevel: number; minLevel?: number | null; locked?: boolean },
): number {
  if (action.locked) return ALWAYS_ASK_LEVEL;
  if (typeof storedLevel !== "number" || !Number.isInteger(storedLevel)) {
    return action.shippedLevel;
  }
  const floor = minAllowedLevel(action);
  return Math.min(ALWAYS_ASK_LEVEL, Math.max(floor, storedLevel));
}

/**
 * Level options offered in Settings for an action with a `minLevel` floor.
 * When `minLevel === 100`, only `Always ask` (101) and `Full Auto (100)` are offered —
 * never any value under 100.
 */
export function actionLevelChoices(action: {
  shippedLevel: number;
  minLevel?: number | null;
  locked?: boolean;
}): ActionLevelChoice[] {
  const floor = minAllowedLevel(action);
  if (floor >= ALWAYS_ASK_LEVEL) {
    return [{ value: ALWAYS_ASK_LEVEL, label: "Always ask" }];
  }
  if (floor >= FULL_AUTO_LEVEL) {
    return [
      { value: ALWAYS_ASK_LEVEL, label: "Always ask" },
      { value: FULL_AUTO_LEVEL, label: "Full Auto (100) only" },
    ];
  }
  const presets = [25, 50, 75, 100].filter((v) => v >= floor);
  const out: ActionLevelChoice[] = [{ value: ALWAYS_ASK_LEVEL, label: "Always ask" }];
  for (const v of presets.reverse()) {
    out.push({ value: v, label: v === 100 ? "Full Auto (100)" : `Level ${v}` });
  }
  return out;
}

/** Parses `action_overrides` from `governance.dial.get` defensively, clamping to `min_level`. */
export function parseActionOverrides(raw: unknown): Record<string, ActionOverrideEntry> {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return {};
  const out: Record<string, ActionOverrideEntry> = {};
  for (const [id, value] of Object.entries(raw as Record<string, unknown>)) {
    if (!value || typeof value !== "object" || Array.isArray(value)) continue;
    const row = value as Record<string, unknown>;
    const rawLevel = row["level"];
    const shipped = row["shipped_level"];
    const minLevel = typeof row["min_level"] === "number" && Number.isInteger(row["min_level"]) ? row["min_level"] : null;
    if (typeof rawLevel !== "number" || !Number.isInteger(rawLevel)) continue;
    const shippedLevel = typeof shipped === "number" && Number.isInteger(shipped) ? shipped : ALWAYS_ASK_LEVEL;
    const clamped = effectiveActionLevel(rawLevel, { shippedLevel, minLevel, locked: false });
    out[id] = { level: clamped, shippedLevel, minLevel };
  }
  return out;
}
