/**
 * Route manager: LAN/mDNS → Tailscale → E2EE relay failover (MOBILE-REMOTE §4,
 * UX §8).
 *
 * - Prefers an authenticated direct route and falls back promptly on loss.
 * - Bounded, sequential attempts (no unbounded racing), each with a timeout.
 * - Route generations discard late connects so the phone never writes through
 *   two live sessions.
 * - Switches emit `TRANSPORT.SWITCHED` with an honest toast
 *   ("switched to relay — LAN lost").
 * - A revoked device stops trying (red state + re-pair CTA), it does not loop.
 */

import type { RouteKind } from "../contracts/model";

export const ROUTE_PREFERENCE: readonly RouteKind[] = Object.freeze(["lan", "tailscale", "tunnel", "relay"]);

export interface RouteSession {
  readonly kind: RouteKind;
  close(): void;
  /** Registers the single close callback the manager uses to fail over. */
  onClosed(callback: (reason: string) => void): void;
}

export interface RouteConnector {
  readonly kind: RouteKind;
  connect(timeoutMs: number): Promise<RouteSession>;
}

/** Thrown by a connector when the host rejects this device (revoked / unknown). */
export class DeviceRevokedError extends Error {
  constructor(message = "this device was revoked") {
    super(message);
    this.name = "DeviceRevokedError";
  }
}

export type ConnectionStatus =
  | { readonly status: "connected"; readonly route: RouteKind; readonly since: number; readonly generation: number }
  | { readonly status: "connecting"; readonly generation: number }
  | { readonly status: "reconnecting"; readonly lost: RouteKind; readonly generation: number }
  | { readonly status: "offline"; readonly since: number; readonly generation: number }
  | { readonly status: "revoked"; readonly generation: number };

export interface TransportSwitchedEvent {
  readonly type: "TRANSPORT.SWITCHED";
  readonly from: RouteKind | null;
  readonly to: RouteKind;
  readonly reason: string;
  readonly at: number;
}

export interface RouteManagerOptions {
  readonly connectors: readonly RouteConnector[];
  readonly now: () => number;
  readonly attemptTimeoutMs?: number;
  readonly onStatus?: (status: ConnectionStatus) => void;
  readonly onSwitch?: (event: TransportSwitchedEvent) => void;
}

const ROUTE_NAMES: Readonly<Record<RouteKind, string>> = { lan: "LAN", tailscale: "Tailscale", tunnel: "Cloudflare Tunnel", relay: "relay" };

export function switchToast(event: TransportSwitchedEvent): string {
  return `switched to ${ROUTE_NAMES[event.to]} — ${event.reason}`;
}

function withTimeout<T>(promise: Promise<T>, ms: number): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("route attempt timed out")), ms);
    promise.then(
      (value) => {
        clearTimeout(timer);
        resolve(value);
      },
      (error: unknown) => {
        clearTimeout(timer);
        reject(error instanceof Error ? error : new Error(String(error)));
      },
    );
  });
}

export class RouteManager {
  readonly #connectors: readonly RouteConnector[];
  readonly #opts: RouteManagerOptions;
  readonly #timeoutMs: number;
  #generation = 0;
  #session: RouteSession | null = null;
  #status: ConnectionStatus = { status: "offline", since: 0, generation: 0 };
  #inflight: Promise<ConnectionStatus> | null = null;
  #lastRoute: RouteKind | null = null;

  constructor(options: RouteManagerOptions) {
    this.#opts = options;
    this.#timeoutMs = options.attemptTimeoutMs ?? 2_000;
    this.#connectors = [...options.connectors].sort(
      (a, b) => ROUTE_PREFERENCE.indexOf(a.kind) - ROUTE_PREFERENCE.indexOf(b.kind),
    );
  }

  get status(): ConnectionStatus {
    return this.#status;
  }

  get activeRoute(): RouteKind | null {
    return this.#status.status === "connected" ? this.#status.route : null;
  }

  get session(): RouteSession | null {
    return this.#session;
  }

  /** Resolves once any in-flight (re)connect has settled. */
  async idle(): Promise<ConnectionStatus> {
    while (this.#inflight) await this.#inflight;
    return this.#status;
  }

  /** Walk the preference order; single-flight. */
  connect(reason = "connected"): Promise<ConnectionStatus> {
    if (this.#status.status === "revoked") return Promise.resolve(this.#status);
    if (this.#inflight) return this.#inflight;
    const run = this.#walk(ROUTE_PREFERENCE, reason).finally(() => {
      this.#inflight = null;
    });
    this.#inflight = run;
    return run;
  }

  /**
   * While on a fallback route, try the better ones; switch only on success so
   * a healthy route stays stable.
   */
  async probeUpgrade(): Promise<boolean> {
    const current = this.activeRoute;
    if (!current || this.#inflight) return false;
    const better = ROUTE_PREFERENCE.slice(0, ROUTE_PREFERENCE.indexOf(current));
    if (better.length === 0) return false;
    const generation = this.#generation;
    for (const kind of better) {
      const connector = this.#connectors.find((c) => c.kind === kind);
      if (!connector) continue;
      try {
        const session = await withTimeout(connector.connect(this.#timeoutMs), this.#timeoutMs);
        if (generation !== this.#generation) {
          session.close();
          return false;
        }
        this.#adopt(session, `${ROUTE_NAMES[kind]} available`);
        return true;
      } catch (error) {
        if (error instanceof DeviceRevokedError) {
          this.#revoke();
          return false;
        }
      }
    }
    return false;
  }

  /** Explicit disconnect (user toggled offline / app background). */
  disconnect(): void {
    this.#generation += 1;
    const session = this.#session;
    this.#session = null;
    session?.close();
    this.#setStatus({ status: "offline", since: this.#opts.now(), generation: this.#generation });
  }

  async #walk(order: readonly RouteKind[], reason: string): Promise<ConnectionStatus> {
    this.#generation += 1;
    const generation = this.#generation;
    if (this.#status.status !== "reconnecting") this.#setStatus({ status: "connecting", generation });
    for (const kind of order) {
      const connector = this.#connectors.find((c) => c.kind === kind);
      if (!connector) continue;
      try {
        const session = await withTimeout(connector.connect(this.#timeoutMs), this.#timeoutMs);
        if (generation !== this.#generation) {
          session.close(); // a newer walk superseded this one
          return this.#status;
        }
        this.#adopt(session, reason);
        return this.#status;
      } catch (error) {
        if (error instanceof DeviceRevokedError) return this.#revoke();
      }
    }
    if (generation === this.#generation) {
      this.#session = null;
      this.#setStatus({ status: "offline", since: this.#opts.now(), generation });
    }
    return this.#status;
  }

  #adopt(session: RouteSession, reason: string): void {
    const previous = this.#session;
    this.#generation += 1;
    const generation = this.#generation;
    this.#session = session;
    previous?.close();
    const from = this.#lastRoute;
    this.#lastRoute = session.kind;
    session.onClosed((closeReason) => {
      if (this.#session !== session) return; // a replaced session closing is expected
      this.#session = null;
      this.#setStatus({ status: "reconnecting", lost: session.kind, generation: this.#generation });
      void this.connect(`${ROUTE_NAMES[session.kind]} lost${closeReason ? ` (${closeReason})` : ""}`);
    });
    this.#setStatus({ status: "connected", route: session.kind, since: this.#opts.now(), generation });
    if (from !== session.kind) {
      this.#opts.onSwitch?.({ type: "TRANSPORT.SWITCHED", from, to: session.kind, reason, at: this.#opts.now() });
    }
  }

  #revoke(): ConnectionStatus {
    this.#generation += 1;
    const session = this.#session;
    this.#session = null;
    session?.close();
    this.#setStatus({ status: "revoked", generation: this.#generation });
    return this.#status;
  }

  #setStatus(status: ConnectionStatus): void {
    this.#status = status;
    this.#opts.onStatus?.(status);
  }
}
