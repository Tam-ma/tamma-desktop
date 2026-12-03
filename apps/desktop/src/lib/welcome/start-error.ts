/**
 * Why Tamma couldn't start, in words people can act on (#241). The host sends a
 * stable `START.*` code with each failure (`apps/desktop/src-tauri/src/daemon_link.rs`
 * `start_code`); the UI shows that code, a one-line reason and a next step from
 * the string catalogue. The raw message is never the reason: it can carry
 * paths, account names or tool output.
 */
import type { MessageKey } from "../i18n/catalog.en";
import type { ConnectionState } from "../stores/daemon.svelte";
import type { LiveConnectionState } from "../ipc/types";

/** Every code the Start step can explain. The last three are decided here, not by the host. */
export const START_ERROR_CODES = [
  "START.BAD_HOME",
  "START.MISSING_PART",
  "START.LAUNCH_FAILED",
  "START.TIMEOUT",
  "START.NOT_RUNNING",
  "START.REFUSED",
  "START.CONNECT_FAILED",
  "START.CONNECTION_LOST",
  "START.RESTART_FAILED",
  "START.FOLDER_ACCESS",
  "START.STOPPING",
  "START.DESKTOP_ONLY",
  "START.UNKNOWN",
] as const;
export type StartErrorCode = (typeof START_ERROR_CODES)[number];

const SLUGS: Record<StartErrorCode, string> = {
  "START.BAD_HOME": "badHome",
  "START.MISSING_PART": "missingPart",
  "START.LAUNCH_FAILED": "launchFailed",
  "START.TIMEOUT": "timeout",
  "START.NOT_RUNNING": "notRunning",
  "START.REFUSED": "refused",
  "START.CONNECT_FAILED": "connectFailed",
  "START.CONNECTION_LOST": "connectionLost",
  "START.RESTART_FAILED": "restartFailed",
  "START.FOLDER_ACCESS": "folderAccess",
  "START.STOPPING": "stopping",
  "START.DESKTOP_ONLY": "desktopOnly",
  "START.UNKNOWN": "unknown",
};

export function isStartErrorCode(code: unknown): code is StartErrorCode {
  return typeof code === "string" && (START_ERROR_CODES as readonly string[]).includes(code);
}

type Live = { state: LiveConnectionState; code?: string | null } | null;

/**
 * The code for the current failure, or `null` while connecting or connected.
 * Unknown codes (an older host, an unexpected transport error) become
 * `START.UNKNOWN` rather than leaking an internal name.
 */
export function startErrorCode(conn: Pick<ConnectionState, "phase" | "native" | "errorCode">, live: Live): StartErrorCode | null {
  if (conn.phase === "idle" || conn.phase === "connecting") return null;
  if (conn.phase === "error") return isStartErrorCode(conn.errorCode) ? conn.errorCode : "START.UNKNOWN";
  if (!live) return conn.native ? "START.UNKNOWN" : "START.DESKTOP_ONLY";
  if (live.state === "connected") return null;
  if (isStartErrorCode(live.code)) return live.code;
  return live.state === "draining" ? "START.STOPPING" : "START.UNKNOWN";
}

/**
 * Catalogue keys for the one-line reason and the next step. A refused folder
 * is named (`{folder}`) only when the host said which configured folder it was.
 */
export function startErrorCopy(code: StartErrorCode, folder?: string | null): { reason: MessageKey; next: MessageKey } {
  const slug = SLUGS[code];
  const reason = code === "START.FOLDER_ACCESS" && folder ? "startError.folderAccess.reasonFolder" : `startError.${slug}.reason`;
  return { reason: reason as MessageKey, next: `startError.${slug}.next` as MessageKey };
}

/**
 * Keep a technical detail safe to show: drop anything path-like, email-like or
 * credential-like, word by word (linear, no backtracking regex).
 */
export function safeDetail(text: string): string {
  const words = text.split(/\s+/).filter(Boolean);
  return words
    .map((w) => {
      const bare = w.replace(/^[("'`[]+|[)"'`\],.;:]+$/g, "");
      if (!bare) return w;
      if (bare.includes("@") && bare.indexOf("@") > 0 && bare.lastIndexOf(".") > bare.indexOf("@")) return "[email]";
      if (bare.startsWith("/") || bare.startsWith("~") || bare.startsWith("\\\\") || /^[A-Za-z]:[\\/]/.test(bare) || (bare.includes("/") && bare.split("/").length > 2) || bare.includes("\\")) return "[path]";
      return w;
    })
    .join(" ");
}
