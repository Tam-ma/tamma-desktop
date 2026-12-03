/**
 * The one story the Tamma AI account page tells: signed in or not, whether this computer is
 * linked (registered with Tamma AI), and whether GitHub updates can connect. The panel, the
 * GitHub updates section and the sign-in toast all read this, so they can't disagree.
 *
 * Linking contacts Tamma AI, and Tamma AI is contacted only while it is on. So signing in with
 * "On this computer" selected leaves the computer unlinked, and linking turns Tamma AI on (only
 * when the person clicks to link).
 */
import type { MessageKey } from "../i18n/catalog.en";
import type { BrainEngine, BrainStatus } from "./tamma-ai";

export type AccountPhase =
  /** Status not read yet, or this Tamma has no Tamma AI support. */
  | "unknown"
  | "signedOut"
  /**
   * A seat is stored but no longer usable: it expired and can't be renewed, or Tamma AI
   * rejected it. The person signs in again.
   */
  | "expired"
  /** Signed in; this computer isn't linked yet. */
  | "notLinked"
  /** Signed in; the last attempt to link this computer failed. */
  | "linkFailed"
  /** Linked, but planning happens on this computer (Tamma AI is off). */
  | "linkedLocal"
  /** Linked and Tamma AI is on. */
  | "ready";

/** Why GitHub updates can't connect yet (null when they can). */
export type GithubBlocker = "unknown" | "signedOut" | "expired" | "notEntitled" | "notLinked" | "linkFailed" | "off" | "notice";

export interface AccountState {
  phase: AccountPhase;
  /** A usable seat is stored (false when signed out or the sign-in expired). */
  signedIn: boolean;
  /** This computer is registered with Tamma AI for the signed-in seat. */
  linked: boolean;
  tammaAiOn: boolean;
  /** The seat includes Tamma AI. */
  entitled: boolean;
  /** The Tamma AI data notice was accepted on this computer. */
  notice: boolean;
  /** Plain reason the last link attempt failed (never the server's own text). */
  linkError: MessageKey | null;
  /** The stable code behind `linkError`, for support (a fixed code, never free text). */
  linkErrorCode: string | null;
  githubBlocker: GithubBlocker | null;
  /** The engine new runs use, once this computer is linked and Tamma AI is on (else null). */
  engine: BrainEngine | null;
  /** One click can fix what blocks GitHub updates (turn on, accept the notice, link). */
  githubFixable: boolean;
}

/** Stable daemon codes are dotted upper-case words; anything else is dropped. */
const STABLE_CODE = /^[A-Z][A-Z0-9_]*(\.[A-Z0-9_]+){0,3}$/;

export function safeCode(code: string | null | undefined): string | null {
  return code && code.length <= 64 && STABLE_CODE.test(code) ? code : null;
}

/** Codes that mean the stored seat itself was refused. */
const SEAT_REFUSED = new Set(["BRAIN.UNAUTHORIZED", "BRAIN.NOT_SIGNED_IN"]);

/** A failed attempt to link this computer, and the stored session it was made with. */
export interface LinkFailure {
  code: string;
  session: string;
}

/**
 * Names the stored session without holding anything secret (its email and expiry). A new
 * sign-in or a renewal changes it, so an old failure never applies to a newer session.
 */
export function sessionKey(status: BrainStatus | null): string {
  return status?.signedIn ? `${status.email ?? ""}|${status.seatExpiresAtMs ?? ""}` : "";
}

/** The failure of a link attempt, bound to the session tammad reports now. */
export function linkFailureFor(status: BrainStatus | null, code: string): LinkFailure {
  return { code, session: sessionKey(status) };
}

/** The stored seat expired and tammad can't renew it. */
export function seatExpired(status: BrainStatus, now: number): boolean {
  return status.signedIn && !status.seatRefreshable && status.seatExpiresAtMs !== null && status.seatExpiresAtMs <= now;
}

/** Maps a failed link's stable code to a plain reason. */
export function linkErrorKey(code: string): MessageKey {
  switch (code) {
    case "BRAIN.UNREACHABLE":
    case "BRAIN.NETWORK":
    case "BRAIN.TIMEOUT":
    case "BRAIN.UNAVAILABLE":
    case "BRAIN.INTERNAL":
    case "BRAIN.HTTP_ERROR":
    case "CELL.UNAVAILABLE":
    case "CELL.UPSTREAM_ERROR":
      return "tammaAi.link.err.offline";
    case "BRAIN.UNAUTHORIZED":
    case "BRAIN.NOT_SIGNED_IN":
      return "tammaAi.link.err.signIn";
    case "ENTITLEMENT.TAMMA_AI_REQUIRED":
      return "tammaAi.link.err.plan";
    case "BRAIN.FORBIDDEN":
    case "BRAIN.CONFLICT":
      return "tammaAi.link.err.refused";
    case "BRAIN.RATE_LIMITED":
      return "tammaAi.link.err.busy";
    case "BRAIN.CONSENT_REQUIRED":
      return "tammaAi.link.err.notice";
    case "DAEMON.NOT_CONNECTED":
    case "DAEMON.CLOSED":
      return "tammaAi.link.err.notRunning";
    default:
      return "tammaAi.link.err.other";
  }
}

/**
 * Derives the account story from tammad's status and the last failed link attempt (if any).
 * A failure applies only to the session it was made with. A failure that says the seat itself
 * was refused marks the sign-in expired; any other is shown until linking succeeds.
 */
export function deriveAccount(status: BrainStatus | null, failure: LinkFailure | null = null, now: number = Date.now()): AccountState {
  if (!status) {
    return {
      phase: "unknown",
      signedIn: false,
      linked: false,
      tammaAiOn: false,
      entitled: false,
      notice: false,
      linkError: null,
      linkErrorCode: null,
      githubBlocker: "unknown",
      engine: null,
      githubFixable: false,
    };
  }
  const stored = status.signedIn;
  const applies = stored && failure !== null && failure.session === sessionKey(status);
  const failedCode = applies ? (safeCode(failure.code) ?? "BRAIN.LOCAL_STATE") : null;
  const expired = stored && (seatExpired(status, now) || (failedCode !== null && SEAT_REFUSED.has(failedCode)));
  const signedIn = stored && !expired;
  const linked = signedIn && status.registered;
  const tammaAiOn = status.enabled;
  const entitled = signedIn && status.entitled;
  const notice = status.workflowConsent;
  const ready = linked && tammaAiOn && notice;
  // GitHub updates are the full Brain's: a paid seat that chose Lite needs that registration too.
  const githubLinked = linked && (status.fullRegistered || status.seatTier === "free");
  // Shown until the computer is ready, even when the step that failed wasn't registration.
  const code = signedIn && !ready ? failedCode : null;
  const failed = code !== null && !linked;
  const phase: AccountPhase = expired
    ? "expired"
    : !signedIn
      ? "signedOut"
      : linked
        ? tammaAiOn
          ? "ready"
          : "linkedLocal"
        : failed
          ? "linkFailed"
          : "notLinked";
  const githubBlocker: GithubBlocker | null = expired
    ? "expired"
    : !signedIn
      ? "signedOut"
      : !entitled
        ? "notEntitled"
        : !githubLinked
          ? failed
            ? "linkFailed"
            : "notLinked"
          : !tammaAiOn
            ? "off"
            : !notice
              ? "notice"
              : null;
  return {
    phase,
    signedIn,
    linked,
    tammaAiOn,
    entitled,
    notice,
    linkError: code ? linkErrorKey(code) : null,
    linkErrorCode: code,
    githubBlocker,
    engine: phase === "ready" ? status.engine : null,
    githubFixable: githubBlocker === "notLinked" || githubBlocker === "linkFailed" || githubBlocker === "off" || githubBlocker === "notice",
  };
}

/**
 * The toast after a browser sign-in finishes, matching the page. Null when the page can't
 * confirm a sign-in (status unreadable or signed out): no toast claims more than the page.
 */
export function signInToast(account: AccountState, email: string | null): { level: "info" | "error"; key: MessageKey; params: Record<string, string> } | null {
  switch (account.phase) {
    case "unknown":
    case "signedOut":
      return null;
    case "expired":
      return { level: "error", key: "tammaAi.signIn.rejected", params: {} };
    case "linkFailed":
      return { level: "error", key: "tammaAi.signIn.linkFailed", params: {} };
    case "notLinked":
      return { level: "info", key: "tammaAi.signIn.notLinked", params: {} };
    default:
      return email
        ? { level: "info", key: "tammaAi.signIn.confirmed", params: { email } }
        : { level: "info", key: "tammaAi.signIn.confirmedNoEmail", params: {} };
  }
}

/** The label of the button that links this computer (it says when it also turns Tamma AI on). */
export function linkButtonKey(account: AccountState): MessageKey {
  if (account.linked) return "tammaAi.link.turnOn";
  if (account.tammaAiOn) return account.notice ? "tammaAi.link" : "tammaAi.link.accept";
  return account.notice ? "tammaAi.link.turnOnAndLink" : "tammaAi.link.acceptTurnOnAndLink";
}

/** The one-click fix in GitHub updates: whatever is missing, then Connect GitHub. */
export function githubFixKey(account: AccountState): MessageKey {
  if (!account.notice) return account.tammaAiOn ? "tammaAi.github.fix.accept" : "tammaAi.github.fix.acceptTurnOnAndLink";
  if (account.linked) return "tammaAi.github.fix.turnOn";
  return account.tammaAiOn ? "tammaAi.github.fix.link" : "tammaAi.github.fix.turnOnAndLink";
}
