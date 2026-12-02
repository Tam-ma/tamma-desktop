/**
 * Sign-ins already on this computer (`provider.signins.detect`), which an account can use
 * instead of signing in again. Kept only in this window's memory: never in local storage,
 * never logged. An email shown here is the person's own, from the tool's own settings.
 */
import type { AccountHome } from "../../../ipc/daemon-ops";
import { daemon } from "../../../stores/daemon.svelte";

export interface ExistingSignIn {
  /** The tool's folder variable (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, ...). */
  readonly variable: string;
  /** Set when only one agent uses this sign-in (GLM's saved key). */
  readonly driver: string | null;
  /** What the account uses: the normal folder, or this folder exactly as found. */
  readonly home: AccountHome;
  /** The folder, with the home folder as `~`. */
  readonly folder: string;
  readonly email: string | null;
  /** A saved API key rather than a sign-in. */
  readonly savedKey: boolean;
  /** The account already using it. */
  readonly usedBy: { readonly instanceId: string; readonly displayName: string } | null;
}

function text(v: unknown): string | null {
  return typeof v === "string" && v.length > 0 ? v : null;
}

function home(v: unknown): AccountHome | null {
  if (v === "system" || v === "isolated") return v;
  if (v && typeof v === "object" && typeof (v as { custom?: unknown }).custom === "string") {
    return { custom: (v as { custom: string }).custom };
  }
  return null;
}

/** Reads tammad's answer; anything malformed is dropped. */
export function normalizeSignIns(raw: unknown): ExistingSignIn[] {
  const rows = raw && typeof raw === "object" ? (raw as { sign_ins?: unknown }).sign_ins : null;
  if (!Array.isArray(rows)) return [];
  const out: ExistingSignIn[] = [];
  for (const row of rows) {
    if (!row || typeof row !== "object") continue;
    const r = row as Record<string, unknown>;
    const variable = text(r["variable"]);
    const h = home(r["account_home"]);
    if (!variable || !h || h === "isolated") continue;
    const used = r["used_by"] as Record<string, unknown> | null | undefined;
    const usedId = used ? text(used["instance_id"]) : null;
    out.push({
      variable,
      driver: text(r["driver"]),
      home: h,
      folder: text(r["folder"]) ?? (typeof h === "object" ? h.custom : ""),
      email: text(r["email"]),
      savedKey: r["saved_key"] === true,
      usedBy: usedId ? { instanceId: usedId, displayName: text(used?.["display_name"]) ?? usedId } : null,
    });
  }
  return out;
}

/** The sign-ins a tool can use, by its folder variable (and agent, for a one-agent sign-in). */
export function signInsFor(all: readonly ExistingSignIn[], driver: string, folderVariable: string | null | undefined): ExistingSignIn[] {
  if (!folderVariable) return [];
  return all.filter((s) => s.variable === folderVariable && (!s.driver || s.driver === driver));
}

export function sameHome(a: AccountHome | undefined, b: AccountHome | undefined): boolean {
  if (typeof a === "object" && typeof b === "object") return a.custom === b.custom;
  return (a ?? "system") === (b ?? "system");
}

/** Whether another account already uses this sign-in. */
export function usedByOther(signIn: ExistingSignIn, instanceId?: string): boolean {
  return !!signIn.usedBy && signIn.usedBy.instanceId.toLowerCase() !== instanceId?.toLowerCase();
}

/** The sign-in a new account starts with: the first one no other account uses. */
export function firstUnused(signIns: readonly ExistingSignIn[]): ExistingSignIn | null {
  return signIns.find((s) => !s.usedBy) ?? null;
}

/**
 * The folder as it will be saved: a typed path equal to the tool's normal folder is the
 * normal sign-in (Tamma checks this too). Trailing slashes don't count.
 */
export function chosenHome(h: AccountHome, normalFolder: string | null | undefined): AccountHome {
  if (typeof h !== "object") return h;
  const path = h.custom.trim();
  const bare = (p: string) => (p.length > 1 ? p.replace(/[/\\]+$/, "") : p);
  if (normalFolder && bare(path) === bare(normalFolder)) return "system";
  return { custom: path };
}

class ExistingSignInsStore {
  list = $state<ExistingSignIn[]>([]);
  #pending: Promise<void> | null = null;

  /** Asks Tamma again; on any failure the list is simply empty. */
  refresh(): Promise<void> {
    this.#pending ??= (async () => {
      try {
        this.list = normalizeSignIns(await daemon.request("daemon_call", { op: { op: "provider_signins_detect" } }));
      } catch {
        this.list = [];
      } finally {
        this.#pending = null;
      }
    })();
    return this.#pending;
  }
}

export const existingSignIns = new ExistingSignInsStore();
