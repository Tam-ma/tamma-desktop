/**
 * Secret requests and account credential variables, as the app sees them: metadata only.
 * Values typed by the person go to Tamma once and are never read back.
 */

export type SecretRequestKind = "deliver" | "save" | "approve_save";

export interface SecretDestination {
  target: "github_secret" | "github_env_secret" | "cloudflare_secret" | "keychain" | "file";
  name: string;
  repo: string | null;
  org: string | null;
  environment: string | null;
  worker: string | null;
  path: string | null;
}

export interface SecretRequestItem {
  id: string;
  projectId: string | null;
  role: string | null;
  kind: SecretRequestKind;
  label: string;
  reason: string;
  url: string | null;
  placeholder: string | null;
  delivery: "secret_ref" | "file" | null;
  destination: SecretDestination | null;
  /** For a project file: whether git already ignores it (otherwise adding it is a separate choice). */
  fileIgnored: boolean | null;
  /** Set only on a card whose save failed: kept on screen with this message until dismissed. */
  failure?: string;
}

export interface SecretEnvVar {
  name: string;
  set: boolean;
  readable: boolean;
  last4: string | null;
  provider: string;
}

const str = (v: unknown): string | null => (typeof v === "string" && v.length > 0 ? v : null);
const obj = (v: unknown): Record<string, unknown> =>
  v && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, unknown>) : {};

const TARGETS = new Set(["github_secret", "github_env_secret", "cloudflare_secret", "keychain", "file"]);

export function parseSecretRequests(raw: unknown): SecretRequestItem[] {
  const list = obj(raw)["requests"];
  if (!Array.isArray(list)) return [];
  const out: SecretRequestItem[] = [];
  for (const row of list) {
    const r = obj(row);
    const id = str(r["request_id"]);
    const kind = str(r["kind"]);
    if (!id || (kind !== "deliver" && kind !== "save" && kind !== "approve_save")) continue;
    const d = obj(r["destination"]);
    const target = str(d["target"]);
    const delivery = str(r["delivery"]);
    out.push({
      id,
      projectId: str(r["project_id"]),
      role: str(r["role"]),
      kind,
      label: str(r["label"]) ?? "A secret",
      reason: str(r["reason"]) ?? "",
      url: str(r["url"])?.startsWith("https://") ? str(r["url"]) : null,
      placeholder: str(r["placeholder"]),
      delivery: delivery === "file" || delivery === "secret_ref" ? delivery : null,
      destination:
        target && TARGETS.has(target)
          ? {
              target: target as SecretDestination["target"],
              name: str(d["name"]) ?? "",
              repo: str(d["repo"]),
              org: str(d["org"]),
              environment: str(d["environment"]),
              worker: str(d["worker"]),
              path: str(d["path"]),
            }
          : null,
      fileIgnored: typeof r["file_ignored"] === "boolean" ? (r["file_ignored"] as boolean) : null,
    });
  }
  return out;
}

export function parseSecretEnv(raw: unknown): SecretEnvVar[] {
  const vars = obj(raw)["vars"];
  if (!Array.isArray(vars)) return [];
  return vars.flatMap((row) => {
    const r = obj(row);
    const name = str(r["name"]);
    if (!name) return [];
    const last4 = str(r["last4"]);
    return [
      {
        name,
        set: r["set"] === true,
        readable: r["readable"] !== false,
        last4: last4 && last4.length <= 4 ? last4 : null,
        provider: str(r["provider"]) ?? "os_keychain",
      },
    ];
  });
}

/** Shown when keys can't go to a secure key store and are kept in a private file instead. */
export const NO_KEY_STORE_NOTE =
  "This computer has no secure key store, so keys are saved in a private file only you can read.";

/** Whether this computer's key store is ready (from `secret_providers_list`). */
export function keyStoreReady(raw: unknown): boolean | null {
  const list = obj(raw)["providers"];
  if (!Array.isArray(list)) return null;
  const keychain = list.map(obj).find((p) => p["id"] === "os_keychain");
  return keychain ? keychain["status"] === "ready" : false;
}

/** Plain sentence for where a secret will be saved. */
export function describeDestination(d: SecretDestination): string {
  switch (d.target) {
    case "github_secret":
      return d.repo ? `GitHub secret ${d.name} in ${d.repo}` : `GitHub secret ${d.name} for the ${d.org ?? ""} organization`;
    case "github_env_secret":
      return `GitHub secret ${d.name} in the ${d.environment ?? ""} environment of ${d.repo ?? ""}`;
    case "cloudflare_secret":
      return d.worker ? `Cloudflare Worker secret ${d.name} on ${d.worker}` : `Cloudflare Worker secret ${d.name}`;
    case "keychain":
      return `${d.name} in this computer's keychain`;
    case "file":
      return `${d.name} in ${d.path ?? "a project file"}`;
  }
}

/** Valid-looking 1Password reference (`op://vault/item/field`). */
export function looksLikeOnePasswordReference(v: string): boolean {
  return /^op:\/\/[^/\s][^/]*\/[^/\s][^/]*(\/[^/\s][^/]*){1,2}(\?[a-z-]+=[A-Za-z0-9_-]+)?$/.test(v.trim());
}
