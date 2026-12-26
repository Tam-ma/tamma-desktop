import type { ServerHello } from "@tamma/document-contracts";
import { i18n } from "../i18n/i18n.svelte";
import type { CommandArgs, CommandName, CommandResult, DaemonEvent, DaemonStatus } from "./types";

export type Unsubscribe = () => void;
export type EventSink = (event: DaemonEvent) => void;

export interface ConnectionInfo {
  /** Source of the projected state. */
  source: "tammad";
  /** Whether native shell commands (tray, quit, deep links) are available. */
  native: boolean;
  handshake: ServerHello;
  daemonStatus: DaemonStatus | null;
  note: string;
  /** Host-supplied read-only experimental launch flags (e.g. `["arabic"]`). */
  experimental?: string[];
  /** Host OS reported by `shell_info` (e.g. `"macos"`, `"windows"`, `"linux"`). */
  platform?: string;
}

/**
 * The one boundary between the UI and the outside world. Exactly one
 * transport is active per app instance, owned by the singleton daemon store.
 */
export interface Transport {
  readonly name: string;
  connect(): Promise<ConnectionInfo>;
  /** Subscribe the single app-level sink. Implementations must support exactly one. */
  subscribe(sink: EventSink): Promise<Unsubscribe>;
  request<K extends CommandName>(command: K, args: CommandArgs<K>): Promise<CommandResult<K>>;
  close(): void;
}

export class TransportError extends Error {
  constructor(
    readonly code: string,
    message: string,
    /** Allow-listed facts the shell passes on with some codes (e.g. the run a status check left). */
    readonly details: Readonly<Record<string, unknown>> | null = null,
  ) {
    super(message);
    this.name = "TransportError";
  }
}

/** An older shell's "Tamma reported an error -32602: …" prefix, and bare JSON-RPC numbers. */
const RAW_RPC_PREFIX = /^Tamma reported an error -?\d+:\s*/;
const RAW_RPC_NUMBER = /\s*\(?-32[0-7]\d\d\)?:?/g;

/** A host error's text as people should see it: never a JSON-RPC number. */
export function plainErrorText(message: string): string {
  return message.replace(RAW_RPC_PREFIX, "").replace(RAW_RPC_NUMBER, "").trim();
}

export function toTransportError(e: unknown): TransportError {
  if (e instanceof TransportError) return e;
  if (typeof e === "object" && e !== null && "code" in e && "message" in e) {
    const { code, message, details } = e as { code: unknown; message: unknown; details?: unknown };
    const facts = typeof details === "object" && details !== null && !Array.isArray(details) ? (details as Record<string, unknown>) : null;
    return new TransportError(String(code), plainErrorText(String(message)), facts);
  }
  return new TransportError("TRANSPORT.UNKNOWN", e instanceof Error ? e.message : String(e));
}

/** Preserve actionable start refusals while keeping uncertain transport outcomes generic. */
export function startFailureMessage(error: unknown, fallback: string): string {
  const reason = toTransportError(error);
  if (reason.code === "PROJECT.GIT_PROGRAMS") return i18n.t("gitPrograms.startRefused");
  return reason.code === "PROJECT.GIT_IDENTITY_MISSING" ? reason.message : fallback;
}
