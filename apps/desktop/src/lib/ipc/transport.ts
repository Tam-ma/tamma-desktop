import type { ServerHello } from "@tamma/document-contracts";
import { CATALOGS, i18n, type MessageKey } from "../i18n/i18n.svelte";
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

/** English prefixes the native host puts in front of a detail it cannot translate. */
const HOST_PREFIX: Readonly<Record<string, string>> = {
  "DAEMON.IO": "Tamma lost its connection: ",
  "DAEMON.BAD_ENDPOINT": "Tamma refused an untrusted address: ",
};

/**
 * The text shown for an error the native host raised. The host speaks English
 * and tags every error with a stable code, so known codes are answered from the
 * catalog in the active language. A code with a variable part (an OS error, a
 * field name) keeps that part as its detail; an unknown code keeps the host's
 * own words.
 */
export function hostErrorMessage(code: string, message: string): string {
  if (code === "DAEMON.NOT_CONNECTED") return i18n.t(message.includes("connecting") ? "error.DAEMON.CONNECTING" : "error.DAEMON.NOT_CONNECTED");
  const key = `error.${code}`;
  if (!Object.prototype.hasOwnProperty.call(CATALOGS.en, key)) return message;
  const prefix = HOST_PREFIX[code];
  const detail = prefix && message.startsWith(prefix) ? message.slice(prefix.length) : message;
  return i18n.t(key as MessageKey, { detail });
}

export function toTransportError(e: unknown): TransportError {
  if (e instanceof TransportError) return e;
  if (typeof e === "object" && e !== null && "code" in e && "message" in e) {
    const { code, message } = e as { code: unknown; message: unknown };
    return new TransportError(String(code), hostErrorMessage(String(code), String(message)));
  }
  return new TransportError("TRANSPORT.UNKNOWN", e instanceof Error ? e.message : String(e));
}
