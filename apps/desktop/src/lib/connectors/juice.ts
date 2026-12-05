/**
 * The Juice design connector as the Connectors page sees it: one sign-in for the
 * person, by browser or by API key. The page never holds a saved key or token;
 * the daemon keeps them in the system keychain and reports only this status.
 */
import { obj } from "../ipc/daemon-ops";

export type JuiceMethod = "oauth" | "api_key";
export type JuiceSignIn = "idle" | "waiting" | "failed";

export interface JuiceStatus {
  connected: boolean;
  method: JuiceMethod | null;
  signIn: JuiceSignIn;
  /** Stable reason for the last failed sign-in, such as `denied`. */
  signInError: string | null;
  /** The daemon's plain sentence for that reason. */
  signInMessage: string | null;
  /** False when this computer has no keychain Tamma can use, so nothing can be saved. */
  storeAvailable: boolean;
}

const text = (v: unknown): string | null => (typeof v === "string" && v.trim() ? v : null);

/** Reads a `connector.juice.*` status. Anything unexpected reads as not connected. */
export function normalizeJuiceStatus(raw: unknown): JuiceStatus {
  const o = obj(raw);
  const method = o["method"];
  const signIn = o["sign_in"];
  return {
    connected: o["connected"] === true,
    method: method === "oauth" || method === "api_key" ? method : null,
    signIn: signIn === "waiting" || signIn === "failed" ? signIn : "idle",
    signInError: text(o["sign_in_error"]),
    signInMessage: text(o["sign_in_message"]),
    storeAvailable: o["store_available"] === true,
  };
}

/** The sign-in page from `connector_juice_sign_in_start`, only when it is a secure web link. */
export function juiceAuthorizeUrl(raw: unknown): string | null {
  const url = text(obj(raw)["authorize_url"]);
  if (!url) return null;
  try {
    return new URL(url).protocol === "https:" ? url : null;
  } catch {
    return null;
  }
}
