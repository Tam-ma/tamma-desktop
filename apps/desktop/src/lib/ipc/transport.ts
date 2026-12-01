import type { ServerHello } from "@tamma/document-contracts";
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
  ) {
    super(message);
    this.name = "TransportError";
  }
}

export function toTransportError(e: unknown): TransportError {
  if (e instanceof TransportError) return e;
  if (typeof e === "object" && e !== null && "code" in e && "message" in e) {
    const { code, message } = e as { code: unknown; message: unknown };
    return new TransportError(String(code), String(message));
  }
  return new TransportError("TRANSPORT.UNKNOWN", e instanceof Error ? e.message : String(e));
}

/** Preserve actionable start refusals while keeping uncertain transport outcomes generic. */
export function startFailureMessage(error: unknown, fallback: string): string {
  const reason = toTransportError(error);
  return reason.code === "PROJECT.GIT_IDENTITY_MISSING" ? reason.message : fallback;
}
