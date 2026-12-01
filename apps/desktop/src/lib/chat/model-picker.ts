/**
 * The message box's model picker (after T3 Code's composer picker,
 * `apps/web/src/components/chat/ProviderModelPicker.tsx` and `ModelPickerContent.tsx`).
 *
 * Pure read model over the accounts `provider.account.list` already discovers: one group per
 * account, each listing its models and the reasoning options the daemon says the model
 * supports. Nothing here calls the daemon; the store feeds it the raw account list.
 */
import { arr, obj, s, sOrNull } from "../ipc/daemon-ops";
import { providerLabel } from "../usage/model";

export interface ModelOptionChoice { id: string; label: string; is_default?: boolean }
export type ModelOption =
  | { id: "reasoning_effort"; label: string; type: "select"; choices: ModelOptionChoice[] }
  | { id: "fast_mode"; label: string; type: "boolean"; choices: ModelOptionChoice[] };

export interface CatalogModel {
  /** The model id sent to the daemon; empty means the account's own default. */
  id: string;
  /** What the person reads (`gpt-5` for `openai/gpt-5`). */
  label: string;
  options: ModelOption[];
}

export interface CatalogAccount {
  instance_id: string;
  /** "Claude Code (work)": the tool and the account signed in to it. */
  label: string;
  provider: string;
  models: CatalogModel[];
  /** False when the account cannot run now (signed out, removed or switched off). */
  available: boolean;
}

/** One row of the picker list. `account` is null for "Default for this project". */
export interface PickerRow {
  key: string;
  label: string;
  /** Secondary text under the label. */
  detail: string;
  account: CatalogAccount | null;
  model: CatalogModel | null;
  disabled: boolean;
}

export const DEFAULT_PICK_KEY = "default";

/** The rows as the list shows them: "Default for this project" alone, then one group per account. */
export interface PickerGroup {
  key: string;
  account: CatalogAccount | null;
  /** Never empty: a group exists once its first row is seen. */
  rows: [PickerRow, ...PickerRow[]];
  /** Index of the group's first row in the flat list (what `aria-activedescendant` points at). */
  offset: number;
}

/** Options a model supports, from the discovered account metadata. */
export function normalizeOptions(raw: unknown): ModelOption[] {
  return arr(raw).flatMap((o): ModelOption[] => {
    const option = obj(o);
    const id = s(option["id"]);
    const label = s(option["label"]);
    const choices = arr(option["choices"]).flatMap((c) => {
      const choice = obj(c);
      const cid = s(choice["id"]);
      return cid ? [{ id: cid, label: s(choice["label"], cid), is_default: choice["is_default"] === true }] : [];
    });
    if (id === "reasoning_effort" && choices.length) return [{ id, label, type: "select", choices }];
    if (id === "fast_mode") return [{ id, label, type: "boolean", choices: [] }];
    return [];
  });
}

/** "Claude Code (work)": the tool's name, then the account when it is not part of it. */
export function accountLabel(a: Record<string, unknown>): string {
  const driver = sOrNull(a["driver"]) ?? "";
  const tool = sOrNull(a["display_name"]) ?? (driver ? providerLabel(driver) : s(a["instance_id"]));
  const account = sOrNull(a["account"]);
  if (!account || account.toLowerCase() === tool.toLowerCase() || tool.toLowerCase().includes(account.toLowerCase())) return tool;
  return `${tool} (${account})`;
}

export function modelLabel(model: string): string {
  if (!model) return "";
  return model.includes("/") ? (model.split("/").pop() ?? model) : model;
}

/** The account list as the picker shows it. Switched-off accounts are left out. */
export function catalogFromAccounts(raw: unknown): CatalogAccount[] {
  return arr(obj(raw)["accounts"]).flatMap((row): CatalogAccount[] => {
    const a = obj(row);
    const instance_id = sOrNull(a["instance_id"]);
    if (!instance_id || a["enabled"] === false) return [];
    const models = arr(a["models"]).filter((m): m is string => typeof m === "string");
    if (a["billing"] === "subscription") models.push("");
    const rawOptions = obj(a["model_options"]);
    return [{
      instance_id,
      label: accountLabel(a),
      provider: s(a["provider"]) || s(a["driver"]),
      available: a["state"] !== "removed" && a["state"] !== "auth_required" && a["state"] !== "sign_out_pending",
      models: models.map((id) => ({ id, label: modelLabel(id), options: normalizeOptions(rawOptions[id]) })),
    }];
  });
}

export function findModel(catalog: CatalogAccount[], instance_id: string, model: string): { account: CatalogAccount; model: CatalogModel } | null {
  const account = catalog.find((a) => a.instance_id === instance_id);
  const found = account?.models.find((m) => m.id === model);
  return account && found ? { account, model: found } : null;
}

/** Rows in display order: the project default first, then every account's models. */
export function pickerRows(catalog: CatalogAccount[]): PickerRow[] {
  const rows: PickerRow[] = catalog.flatMap((account) =>
    account.models.map((model) => ({
      key: `${account.instance_id}\u0000${model.id}`,
      label: modelLabel(model.id),
      detail: account.label,
      account,
      model,
      disabled: !account.available,
    })),
  );
  return [{ key: DEFAULT_PICK_KEY, label: "", detail: "", account: null, model: null, disabled: false }, ...rows];
}

/**
 * Every word of `query` must appear in the model, the account or the provider (case-insensitive);
 * a word at the start of a name ranks higher, and the "Default for this project" row stays first.
 */
export function searchRows(rows: PickerRow[], query: string): PickerRow[] {
  const terms = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  if (!terms.length) return rows;
  const score = (r: PickerRow): number => {
    const haystacks = [r.label.toLowerCase(), r.detail.toLowerCase(), r.account?.provider.toLowerCase() ?? ""];
    let total = 0;
    for (const term of terms) {
      const best = Math.max(...haystacks.map((h) => (h.startsWith(term) ? 2 : h.includes(term) ? 1 : -1)));
      if (best < 0) return -1;
      total += best;
    }
    return total;
  };
  const head = rows.filter((r) => r.account === null);
  return [...head, ...rows.filter((r) => r.account !== null).map((r) => ({ r, s: score(r) })).filter((x) => x.s >= 0).sort((a, b) => b.s - a.s).map((x) => x.r)];
}

/** Groups rows by account in first-appearance order; flattening the groups gives `rows` back. */
export function groupedRows(rows: PickerRow[]): PickerGroup[] {
  const groups: PickerGroup[] = [];
  const byKey = new Map<string, PickerGroup>();
  rows.forEach((row, index) => {
    const key = row.account?.instance_id ?? DEFAULT_PICK_KEY;
    const group = byKey.get(key);
    if (group) group.rows.push(row);
    else {
      const created: PickerGroup = { key, account: row.account, rows: [row], offset: index };
      byKey.set(key, created);
      groups.push(created);
    }
  });
  return groups;
}
