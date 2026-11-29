/**
 * Desktop half of the D1-5 live handoff.
 *
 * Inbound: a validated `tamma://workflow/<id>?cursor=<seq>&tab=<mode>` route
 * focuses the exact workflow and canvas mode. It never starts work, never
 * replays a turn and never touches unread watermarks — the daemon stream is the
 * single source of truth and the cursor only records how far the other surface
 * had rendered.
 *
 * Outbound: "Open in terminal" produces the direct argv `tamma attach <id>
 * --cursor <seq>` from validated values only (never from free text), so the
 * copied command cannot carry shell metacharacters or secrets.
 */

export type HandoffTab = "thread" | "pr" | "diff" | "lawh" | "terminal";

export const HANDOFF_TABS: readonly HandoffTab[] = ["thread", "pr", "diff", "lawh", "terminal"];

/** Desktop route identifier grammar, mirrored from `src-tauri/src/deep_link.rs`. */
const ID_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/;

export function isHandoffId(id: string): boolean {
  return ID_RE.test(id) && !id.includes("..");
}

/** Largest cursor the webview can represent exactly. */
export const MAX_CURSOR = Number.MAX_SAFE_INTEGER;

function validCursor(cursor: number | undefined): cursor is number {
  return cursor !== undefined && Number.isInteger(cursor) && cursor >= 0 && cursor <= MAX_CURSOR;
}

/** Canonical CLI → Desktop handoff link. */
export function handoffRoute(workflowId: string, cursor: number, tab: HandoffTab = "thread"): string {
  if (!isHandoffId(workflowId)) throw new Error("invalid workflow id");
  if (!validCursor(cursor)) throw new Error("invalid cursor");
  if (!HANDOFF_TABS.includes(tab)) throw new Error("invalid tab");
  return `tamma://workflow/${workflowId}?cursor=${cursor}&tab=${tab}`;
}

/** Direct argv for the reverse handoff (Desktop → terminal). */
export function attachArgv(workflowId: string, cursor?: number, terminalId?: string): string[] {
  if (!isHandoffId(workflowId)) throw new Error("invalid workflow id");
  const argv = ["tamma", "attach", workflowId];
  if (validCursor(cursor)) argv.push("--cursor", String(cursor));
  if (terminalId !== undefined) {
    if (!isHandoffId(terminalId)) throw new Error("invalid terminal id");
    argv.push("--pty", terminalId);
  }
  return argv;
}

/** The argv joined for display / clipboard. Safe because every element matched `ID_RE`. */
export function attachCommand(workflowId: string, cursor?: number, terminalId?: string): string {
  return attachArgv(workflowId, cursor, terminalId).join(" ");
}

/** Where a handoff landed, kept so the UI can show "resumed after seq N". */
export interface HandoffReceipt {
  workflowId: string;
  cursor: number | null;
  tab: HandoffTab;
  at: number;
}

/** Right-pane / dock target for a requested canvas mode. */
export function placementFor(tab: HandoffTab): { right?: "diff" | "lawh"; dock?: "terminal" } {
  switch (tab) {
    case "pr":
    case "diff":
      return { right: "diff" };
    case "lawh":
      return { right: "lawh" };
    case "terminal":
      return { dock: "terminal" };
    case "thread":
      return {};
  }
}

/** Copies text to the clipboard when the platform allows it. */
export async function copyText(text: string): Promise<boolean> {
  try {
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Clipboard permission denied: the caller shows the command instead.
  }
  return false;
}
