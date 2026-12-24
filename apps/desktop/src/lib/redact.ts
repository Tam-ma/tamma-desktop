/**
 * Credential hygiene for anything rendered, logged or announced (D6-1 AC4,
 * D6-4 AC7, D8-6 publication preview). Linear-time scans only: no
 * backtracking regex over untrusted text.
 *
 * Token prefixes are assembled at runtime so this file never contains a
 * literal credential-shaped string (the repo's secret-hygiene grep stays at
 * zero matches).
 */
import { i18n } from "./i18n/i18n.svelte";

const dash = (...parts: string[]) => parts.join("-");
const under = (...parts: string[]) => parts.join("_");

/** Well-known credential prefixes (Anthropic, OpenAI, GitHub, GitLab, Linear, Slack). */
export const SECRET_PREFIXES: readonly string[] = [
  `${dash("sk", "ant")}-`,
  `${dash("sk", "proj")}-`,
  `${under("ghp")}_`,
  `${under("gho")}_`,
  `${under("ghs")}_`,
  `${under("ghu")}_`,
  `${under("github", "pat")}_`,
  `${dash("glpat")}-`,
  `${under("lin", "api")}_`,
  `${dash("xoxb")}-`,
  `${dash("xoxp")}-`,
];

export const REDACTED = "[redacted]";

const isTokenChar = (c: string): boolean => /^[A-Za-z0-9_\-.=+/]$/.test(c);

/** Replace every credential-shaped run (known prefix + ≥ 6 token chars, or `Bearer <token>`). */
export function redactSecrets(text: string): string {
  if (!text) return text;
  let out = "";
  let i = 0;
  outer: while (i < text.length) {
    for (const prefix of SECRET_PREFIXES) {
      if (text.startsWith(prefix, i)) {
        let j = i + prefix.length;
        while (j < text.length && isTokenChar(text[j] ?? "")) j += 1;
        if (j - i - prefix.length >= 6) {
          out += REDACTED;
          i = j;
          continue outer;
        }
      }
    }
    if (text.startsWith("Bearer ", i)) {
      let j = i + 7;
      while (j < text.length && isTokenChar(text[j] ?? "")) j += 1;
      if (j - i - 7 >= 8) {
        out += `Bearer ${REDACTED}`;
        i = j;
        continue;
      }
    }
    out += text[i];
    i += 1;
  }
  return out;
}

/** Keys whose values are never rendered, whatever they contain. */
const SECRET_KEYS = new Set(["token", "secret", "password", "credential", "credentials", "cookie", "api_key", "apikey", "access_token", "refresh_token", "authorization"]);
/** Provider-native session handles: summarized as present, never shown (D6-4 AC7). */
const NATIVE_SESSION_KEYS = new Set(["session_id", "sessionid", "native_session_id", "nativesessionid", "native_thread_id", "target_native_thread_id", "source_native_thread_id", "thread_handle", "conversation_id"]);

/** Deep-redact an untrusted JSON value for display. */
export function redactValue(v: unknown, depth = 0): unknown {
  if (depth > 12) return REDACTED;
  if (typeof v === "string") return redactSecrets(v);
  if (Array.isArray(v)) return v.slice(0, 500).map((x) => redactValue(x, depth + 1));
  if (v && typeof v === "object") {
    const out: Record<string, unknown> = {};
    for (const [k, x] of Object.entries(v as Record<string, unknown>)) {
      const key = k.toLowerCase();
      if (SECRET_KEYS.has(key)) out[k] = REDACTED;
      else if (NATIVE_SESSION_KEYS.has(key)) out[k] = x ? i18n.t("redact.session") : x;
      else out[k] = redactValue(x, depth + 1);
    }
    return out;
  }
  return v;
}
