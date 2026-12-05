/**
 * D5-5 integrated terminal model over tammad's `pty.*` methods.
 *
 * - **Bounded scrollback ring:** output is appended into a line ring capped by
 *   both line count and bytes, so a chatty process can never grow the webview
 *   without bound. tammad keeps its own retained window (`retained_from`);
 *   when the UI cursor falls behind it, the gap is shown, not hidden.
 * - **Single-writer lease:** only the lease holder may write/resize. Writes
 *   carry the lease `fence` and a monotonically increasing `frame`; a
 *   takeover by another client bumps the fence and our writes are refused.
 */
import { arr, b, n, nOrNull, obj, s, sOrNull } from "../ipc/daemon-ops";

export const DEFAULT_MAX_LINES = 5_000;
export const DEFAULT_MAX_BYTES = 1_000_000;

// CSI / OSC / single-char escapes. Rendering is plain text: escapes are stripped,
// never interpreted, so output cannot spoof UI chrome.
// eslint-disable-next-line no-control-regex
const ANSI = /\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\-_]/g;
// eslint-disable-next-line no-control-regex
const CONTROL = /[\x00-\x08\x0b\x0c\x0e-\x1f\x7f]/g;
const UTF8 = new TextEncoder();

type EscapeState = "normal" | "esc" | "csi_param" | "csi_inter" | "osc" | "osc_esc";

function isStrippedControl(code: number): boolean {
  return code <= 0x08 || code === 0x0b || code === 0x0c || (code >= 0x0e && code <= 0x1f) || code === 0x7f;
}

function utf8ByteLength(text: string): number {
  return UTF8.encode(text).byteLength;
}

function codePointUtf8Bytes(cp: number): number {
  if (cp <= 0x7f) return 1;
  if (cp <= 0x7ff) return 2;
  if (cp <= 0xffff) return 3;
  return 4;
}

function trimStartToUtf8Bytes(text: string, maxBytes: number): string {
  if (maxBytes <= 0 || !text) return "";
  let used = 0;
  let start = text.length;
  while (start > 0) {
    let step = 1;
    let cp = text.charCodeAt(start - 1);
    if (cp >= 0xdc00 && cp <= 0xdfff && start >= 2) {
      const hi = text.charCodeAt(start - 2);
      if (hi >= 0xd800 && hi <= 0xdbff) {
        cp = ((hi - 0xd800) << 10) + (cp - 0xdc00) + 0x10000;
        step = 2;
      }
    }
    const size = codePointUtf8Bytes(cp);
    if (used + size > maxBytes) break;
    used += size;
    start -= step;
  }
  return text.slice(start);
}

function collapseCarriageReturns(raw: string): string {
  if (!raw.includes("\r")) return raw;
  const trailingCr = raw.endsWith("\r");
  const last = raw.split("\r").filter(Boolean).at(-1) ?? "";
  return trailingCr ? `${last}\r` : last;
}

export function stripAnsi(text: string): string {
  return text.replace(ANSI, "").replace(CONTROL, "");
}

export interface RingLine {
  id: number;
  text: string;
}

export class ScrollbackRing {
  private lines: RingLine[] = [];
  private partial = "";
  private escapeState: EscapeState = "normal";
  private bytes = 0;
  private nextId = 1;
  /** Lines evicted to honour the caps (shown as a "trimmed" marker). */
  dropped = 0;

  constructor(
    readonly maxLines = DEFAULT_MAX_LINES,
    readonly maxBytes = DEFAULT_MAX_BYTES,
  ) {}

  private consumeEscapes(chunk: string): string {
    let out = "";
    let i = 0;
    const len = chunk.length;
    while (i < len) {
      if (this.escapeState === "normal") {
        const start = i;
        while (i < len) {
          const code = chunk.charCodeAt(i);
          if (code === 0x1b || isStrippedControl(code)) break;
          i += 1;
        }
        if (i > start) out += chunk.slice(start, i);
        if (i >= len) break;
        const code = chunk.charCodeAt(i);
        i += 1;
        if (code === 0x1b) this.escapeState = "esc";
        continue;
      }

      const code = chunk.charCodeAt(i);
      switch (this.escapeState) {
        case "esc":
          i += 1;
          if (code === 0x5b) {
            this.escapeState = "csi_param";
          } else if (code === 0x5d) {
            this.escapeState = "osc";
          } else if ((code >= 0x40 && code <= 0x5a) || code === 0x5c || code === 0x5e || code === 0x5f) {
            this.escapeState = "normal";
          } else {
            this.escapeState = "normal";
            i -= 1;
          }
          break;
        case "csi_param":
          i += 1;
          if (code >= 0x30 && code <= 0x3f) {
            // Parameter byte; stay in csi_param.
          } else if (code >= 0x20 && code <= 0x2f) {
            this.escapeState = "csi_inter";
          } else if (code >= 0x40 && code <= 0x7e) {
            this.escapeState = "normal";
          } else {
            this.escapeState = "normal";
            i -= 1;
          }
          break;
        case "csi_inter":
          i += 1;
          if (code >= 0x20 && code <= 0x2f) {
            // Intermediate byte; stay in csi_inter.
          } else if (code >= 0x40 && code <= 0x7e) {
            this.escapeState = "normal";
          } else {
            this.escapeState = "normal";
            i -= 1;
          }
          break;
        case "osc":
          while (i < len) {
            const c = chunk.charCodeAt(i);
            i += 1;
            if (c === 0x07) {
              this.escapeState = "normal";
              break;
            }
            if (c === 0x1b) {
              this.escapeState = "osc_esc";
              break;
            }
          }
          break;
        case "osc_esc":
          i += 1;
          if (code === 0x5c) {
            this.escapeState = "normal";
          } else {
            this.escapeState = "esc";
            i -= 1;
          }
          break;
      }
    }
    return out;
  }

  append(chunk: string): void {
    const text = this.consumeEscapes(chunk).replace(/\r\n/g, "\n");
    const parts = (this.partial + text).split("\n");
    this.partial = collapseCarriageReturns(parts.pop() ?? "");
    for (const raw of parts) {
      // A bare \r rewrites the line (progress bars): keep the last frame.
      const line = raw.includes("\r") ? (raw.split("\r").filter(Boolean).at(-1) ?? "") : raw;
      this.lines.push({ id: this.nextId++, text: line });
      this.bytes += utf8ByteLength(line) + 1;
    }
    let partialBytes = utf8ByteLength(this.partial);
    while (this.lines.length > this.maxLines || this.bytes + partialBytes > this.maxBytes) {
      const gone = this.lines.shift();
      if (!gone) break;
      this.bytes -= utf8ByteLength(gone.text) + 1;
      this.dropped += 1;
    }
    if (partialBytes > this.maxBytes) {
      this.partial = trimStartToUtf8Bytes(this.partial, this.maxBytes);
      partialBytes = utf8ByteLength(this.partial);
    }
  }

  /** Lines plus the in-progress (unterminated) line, for rendering. */
  view(): RingLine[] {
    const partial = this.partial.includes("\r") ? (this.partial.split("\r").filter(Boolean).at(-1) ?? "") : this.partial;
    return partial ? [...this.lines, { id: -1, text: partial }] : this.lines.slice();
  }

  get size(): number {
    return this.lines.length;
  }

  get byteSize(): number {
    return this.bytes + utf8ByteLength(this.partial);
  }

  clear(): void {
    this.lines = [];
    this.partial = "";
    this.escapeState = "normal";
    this.bytes = 0;
  }
}

export interface TerminalInfo {
  id: string;
  epoch: string;
  program: string;
  cwdLabel: string;
  worktreeId: string | null;
  rows: number;
  cols: number;
  head: number;
  retainedFrom: number;
  leaseHolder: number | null;
  leaseFence: number | null;
  exitCode: number | null;
  exited: boolean;
}

/** Only the last path segment is ever shown (no home-directory leaks in UI). */
export function cwdLabel(cwd: string): string {
  const parts = cwd.split(/[\\/]/).filter(Boolean);
  return parts.length ? `…/${parts.at(-1)}` : cwd || "—";
}

export function normalizeTerminal(raw: unknown): TerminalInfo | null {
  const o = obj(raw);
  const id = sOrNull(o["terminal_id"]);
  if (!id) return null;
  const size = obj(o["size"]);
  const exit = o["exit"];
  return {
    id,
    epoch: s(o["epoch"]),
    program: s(o["program"]) || "shell",
    cwdLabel: cwdLabel(s(o["cwd"])),
    worktreeId: sOrNull(o["worktree_id"]),
    rows: n(size["rows"], 24),
    cols: n(size["cols"], 80),
    head: n(o["head"]),
    retainedFrom: n(o["retained_from"]),
    leaseHolder: nOrNull(o["lease_holder"]),
    leaseFence: nOrNull(o["lease_fence"]),
    exitCode: exit && typeof exit === "object" ? nOrNull(obj(exit)["code"]) : null,
    exited: !!exit && typeof exit === "object",
  };
}

export function normalizeTerminals(raw: unknown): TerminalInfo[] {
  return arr(obj(raw)["terminals"])
    .map(normalizeTerminal)
    .filter((t): t is TerminalInfo => t !== null);
}

export interface OutputPage {
  epoch: string;
  from: number;
  next: number;
  head: number;
  retainedFrom: number;
  data: string;
  more: boolean;
  reset: boolean;
}

export function normalizeOutput(raw: unknown, decode: (b64: string) => string): OutputPage {
  const o = obj(raw);
  return {
    epoch: s(o["epoch"]),
    from: n(o["from"]),
    next: n(o["next"]),
    head: n(o["head"]),
    retainedFrom: n(o["retained_from"]),
    data: decode(s(o["data"])),
    more: b(o["more"]),
    reset: o["reset"] != null && typeof o["reset"] === "object",
  };
}

// -- Lease ---------------------------------------------------------------------

export interface LeaseGrant {
  fence: number;
  holder: number;
  ttlMs: number;
  tookOver: boolean;
  acquiredAt: number;
}

export function normalizeGrant(raw: unknown, now: number): LeaseGrant | null {
  const o = obj(raw);
  const fence = nOrNull(o["fence"]);
  const holder = nOrNull(o["holder"]);
  if (fence === null || holder === null) return null;
  return { fence, holder, ttlMs: n(o["ttl_ms"], 30_000), tookOver: b(o["took_over"]), acquiredAt: now };
}

export type LeaseState = "mine" | "other" | "free" | "expired";

/** Who may write right now, reconciling our grant with tammad's view. */
export function leaseState(t: TerminalInfo, grant: LeaseGrant | null, now: number): LeaseState {
  if (grant) {
    if (t.leaseFence !== null && t.leaseFence !== grant.fence) return "other";
    if (now - grant.acquiredAt > grant.ttlMs) return "expired";
    return "mine";
  }
  return t.leaseHolder !== null ? "other" : "free";
}

/** Renew at half the TTL so the lease never lapses while the user types. */
export function shouldRenew(grant: LeaseGrant | null, now: number): boolean {
  return !!grant && now - grant.acquiredAt >= grant.ttlMs / 2;
}

/** A `Held` refusal from `pty.lease.acquire` (another writer owns it). */
export function heldExpiresIn(error: unknown): number | null {
  const msg = error instanceof Error ? error.message : String(error);
  const m = /expires in (\d+) ms/.exec(msg);
  return m ? Number(m[1]) : null;
}
