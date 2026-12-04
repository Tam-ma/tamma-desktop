// The pre-commit secret check (`secret_hook.*`): the global switch and each project's state.
// The daemon answers codes only; hook paths never leave it.
import type { MessageKey } from "../i18n/catalog.en";
import { b, obj, sOrNull } from "../ipc/daemon-ops";

export interface ProjectSecretHook {
  /** The project's own switch; null follows the global one. */
  project: boolean | null;
  /** What is in effect. */
  enabled: boolean;
  /** `installed`, `chained`, `refused`, `off`, `no-git` or `failed`; null before the first sync. */
  state: string | null;
  /** Why it was refused (a code). */
  reason: string | null;
}

export interface SecretHookStatus {
  enabled: boolean;
  projects: Record<string, ProjectSecretHook>;
}

export function parseSecretHookStatus(raw: unknown): SecretHookStatus {
  const top = obj(raw);
  const projects: Record<string, ProjectSecretHook> = {};
  for (const [id, value] of Object.entries(obj(top["projects"]))) {
    const p = obj(value);
    const own = p["project"];
    projects[id] = {
      project: typeof own === "boolean" ? own : null,
      enabled: b(p["enabled"]),
      state: sOrNull(p["state"]),
      reason: sOrNull(p["reason"]),
    };
  }
  // A missing or odd global switch reads as on: it is the default.
  return { enabled: top["enabled"] !== false, projects };
}

const REASONS: Record<string, MessageKey> = {
  "hooks-path-husky": "secretHook.reason.hooksPathHusky",
  "hooks-path": "secretHook.reason.hooksPath",
  "pre-commit-framework": "secretHook.reason.preCommitFramework",
  husky: "secretHook.reason.husky",
  lefthook: "secretHook.reason.lefthook",
  "not-shell": "secretHook.reason.notShell",
  "not-a-file": "secretHook.reason.notAFile",
  "not-executable": "secretHook.reason.notExecutable",
  "managed-block-changed": "secretHook.reason.managedBlockChanged",
  "not-repo-top": "secretHook.reason.notRepoTop",
  "cli-unavailable": "secretHook.reason.cliUnavailable",
};

const STATES: Record<string, MessageKey> = {
  installed: "secretHook.state.installed",
  chained: "secretHook.state.chained",
  off: "secretHook.state.off",
  "no-git": "secretHook.state.noGit",
  failed: "secretHook.state.failed",
};

/** The line Settings shows for a project's hook, or null when there is nothing to say yet. */
export function secretHookLine(p: ProjectSecretHook | undefined): { key: MessageKey; warn: boolean } | null {
  if (!p?.state) return null;
  if (p.state === "refused") {
    const key = (p.reason && REASONS[p.reason]) || "secretHook.state.failed";
    return { key, warn: true };
  }
  const key = STATES[p.state];
  return key ? { key, warn: p.state === "failed" } : null;
}
