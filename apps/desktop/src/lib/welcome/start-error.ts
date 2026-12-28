/**
 * Why Tamma couldn't start, in words people can act on (#241). The host sends a
 * stable `START.*` code with each failure (`apps/desktop/src-tauri/src/daemon_link.rs`
 * `start_code`); the UI shows that code, a one-line reason and a next step from
 * the string catalogue. The raw message is never the reason: it can carry
 * paths, account names or tool output.
 */
import type { MessageKey } from "../i18n/catalog.en";
import { i18n } from "../i18n/i18n.svelte";
import { redactSecrets } from "../redact";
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
  "START.OLD_SERVICE_BUSY",
  "START.OLD_SERVICE_MANUAL",
  "START.STOPPED",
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
  "START.OLD_SERVICE_BUSY": "oldServiceBusy",
  "START.OLD_SERVICE_MANUAL": "oldServiceManual",
  "START.STOPPED": "stopped",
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

const REDACTED = "[redacted]";
/** Key names whose `key=value` / `key: value` values are credentials. */
const SECRET_KEY = /token|api[_-]?key|apikey|password|passwd|secret|credential|auth|cookie|session/i;

/**
 * Keep a technical detail safe to show (#241): credentials, paths and
 * addresses are removed before anything is split on whitespace, so a path
 * with spaces can't leak its tail. Each pattern is a single linear pass
 * (simple character classes, no nested quantifiers).
 *
 * The configured folder of `START.FOLDER_ACCESS` is never read from here: it
 * comes from the host separately (`errorFolder`) and appears in that message only.
 */
export function safeDetail(text: string): string {
  let s = redactSecrets(text);
  // JSON Web Tokens: three base64url parts, header starting `eyJ`.
  s = s.replace(/\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]*)?/g, REDACTED);
  // HTTP auth values.
  s = s.replace(/\b(Bearer|Basic|Token)\s+[A-Za-z0-9._~+/=-]+/gi, (_m, scheme: string) => `${scheme} ${REDACTED}`);
  // Any `sk-…` style key, beyond the known prefixes.
  s = s.replace(/\bsk-[A-Za-z0-9_-]{6,}/g, REDACTED);
  // Addresses, with or without a dot in the host (`alice@localhost`).
  s = s.replace(/[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+/g, "[email]");
  // Path runs, spaces included, up to punctuation that ends a path in a message.
  s = s.replace(/(^|[\s=("'[])(?:~[\\/]|\/|\\\\|[A-Za-z]:[\\/])[^\n"'()[\],;:]*/g, (_m, lead: string) => `${lead}[path]`);
  // Credentials as `key=value` / `key: value`.
  s = s.replace(/\b([A-Za-z0-9_.-]+)(\s*[=:]\s*)("[^"]*"|'[^']*'|[^\s,;&)]+)/g, (m, key: string, sep: string) =>
    SECRET_KEY.test(key) ? `${key}${sep}${REDACTED}` : m,
  );
  // Whatever is left that still looks like a relative path.
  return s
    .split(/\s+/)
    .filter(Boolean)
    .map((w) => (w.includes("\\") || w.split("/").length > 2 ? "[path]" : w))
    .join(" ");
}

/**
 * Text that may stand in for a raw connection reason (tooltips, notices,
 * panels): the catalogue's reason when the code is known, else the scrubbed
 * detail. Never the raw reason.
 */
export function connectionReason(code: string | null | undefined, reason: string | null | undefined): string {
  if (isStartErrorCode(code)) return i18n.t(startErrorCopy(code).reason);
  return reason ? safeDetail(reason) : "";
}

/** A connection tooltip: the current failure's catalogue reason, else the scrubbed note. */
export function connectionTitle(conn: Pick<ConnectionState, "phase" | "native" | "errorCode" | "note">, live: Live): string {
  const code = startErrorCode(conn, live);
  return code ? i18n.t(startErrorCopy(code).reason) : safeDetail(conn.note);
}
