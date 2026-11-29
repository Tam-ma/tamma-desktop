/**
 * Phone half of the pairing flow (UX §2): scan → device keys → SAS compare →
 * host approval queue → paired, with explicit terminal failures (expired,
 * SAS mismatch, rejected, revoked) — never a silent retry loop.
 *
 * The host approves and revokes; the phone only learns the verdict. Each
 * invitation is single-use: a consumed or failed invitation cannot be
 * replayed from this phone either.
 */

import type { Sha256 } from "../core/bytes";
import { parsePairingQr, type PairingInvitation, type QrParseError } from "./qr";
import { deriveSas, sasMatches } from "@tamma/saqr-protocol/sas";

export interface DeviceKeyInfo {
  readonly deviceId: string;
  /** Thumbprint of the hardware-backed DPoP key. */
  readonly jkt: string;
  readonly noiseFingerprint: string;
}

export type PairingStage =
  | { readonly stage: "idle" }
  | { readonly stage: "scanned"; readonly invitation: PairingInvitation }
  | { readonly stage: "comparing"; readonly invitation: PairingInvitation; readonly device: DeviceKeyInfo; readonly sas: string }
  | { readonly stage: "awaiting-approval"; readonly invitation: PairingInvitation; readonly device: DeviceKeyInfo; readonly sas: string }
  | { readonly stage: "paired"; readonly hostId: string; readonly device: DeviceKeyInfo; readonly pairedAt: number }
  | { readonly stage: "failed"; readonly reason: PairingFailure }
  | { readonly stage: "revoked"; readonly hostId: string; readonly at: number };

export type PairingFailure = QrParseError | "invitation-used" | "sas-mismatch" | "rejected-by-host";

export const PAIRING_FAILURE_COPY: Readonly<Record<PairingFailure, string>> = Object.freeze({
  "not-a-pairing-code": "That QR code is not a Tamma pairing code.",
  "unsupported-version": "This pairing code needs a newer version of the app.",
  malformed: "The pairing code is damaged. Generate a new one on your workstation.",
  expired: "The pairing code expired. Generate a new one on your workstation.",
  "invitation-used": "This pairing code was already used. Generate a new one on your workstation.",
  "sas-mismatch": "The codes did not match. Pairing stopped — start again with a new code.",
  "rejected-by-host": "Your workstation rejected this device.",
});

export interface PairingDeps {
  readonly now: () => number;
  readonly sha256: Sha256;
  readonly newNonce: () => string;
  readonly generateDeviceKeys: () => Promise<DeviceKeyInfo>;
}

export class PairingSession {
  readonly #deps: PairingDeps;
  readonly #usedInvitations = new Set<string>();
  #stage: PairingStage = { stage: "idle" };
  readonly #listeners = new Set<(stage: PairingStage) => void>();

  constructor(deps: PairingDeps) {
    this.#deps = deps;
  }

  get stage(): PairingStage {
    return this.#stage;
  }

  subscribe(listener: (stage: PairingStage) => void): () => void {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  }

  scan(raw: string): PairingStage {
    const parsed = parsePairingQr(raw, this.#deps.now());
    if (!parsed.ok) return this.#set({ stage: "failed", reason: parsed.error });
    if (this.#usedInvitations.has(parsed.invitation.invitation)) {
      return this.#set({ stage: "failed", reason: "invitation-used" });
    }
    this.#usedInvitations.add(parsed.invitation.invitation);
    return this.#set({ stage: "scanned", invitation: parsed.invitation });
  }

  /** Generate the device keypair and derive the SAS shown on both screens. */
  async prepareKeys(): Promise<PairingStage> {
    const current = this.#stage;
    if (current.stage !== "scanned") throw new Error(`cannot prepare keys in stage ${current.stage}`);
    if (this.#expired(current.invitation)) return this.#set({ stage: "failed", reason: "expired" });
    const device = await this.#deps.generateDeviceKeys();
    const sas = await deriveSas(
      {
        hostSigningFingerprint: current.invitation.hostSigningFingerprint,
        hostNoiseFingerprint: current.invitation.hostNoiseFingerprint,
        deviceJkt: device.jkt,
        deviceNoiseFingerprint: device.noiseFingerprint,
        invitation: current.invitation.invitation,
        nonce: this.#deps.newNonce(),
      },
      this.#deps.sha256,
    );
    if (this.#stage !== current) return this.#stage; // cancelled meanwhile
    return this.#set({ stage: "comparing", invitation: current.invitation, device, sas });
  }

  /**
   * The user confirms the code on the workstation matches (tap), or types the
   * workstation's code. A mismatch is terminal: full re-run with a new code.
   */
  confirmSas(match: boolean | { readonly typed: string }): PairingStage {
    const current = this.#stage;
    if (current.stage !== "comparing") throw new Error(`cannot confirm SAS in stage ${current.stage}`);
    if (this.#expired(current.invitation)) return this.#set({ stage: "failed", reason: "expired" });
    const ok = typeof match === "boolean" ? match : sasMatches(current.sas, match.typed);
    if (!ok) return this.#set({ stage: "failed", reason: "sas-mismatch" });
    return this.#set({ stage: "awaiting-approval", invitation: current.invitation, device: current.device, sas: current.sas });
  }

  /** The host's verdict from its approval queue. */
  hostVerdict(verdict: "approved" | "rejected"): PairingStage {
    const current = this.#stage;
    if (current.stage !== "awaiting-approval") throw new Error(`no pending approval in stage ${current.stage}`);
    if (verdict === "rejected") return this.#set({ stage: "failed", reason: "rejected-by-host" });
    return this.#set({ stage: "paired", hostId: current.invitation.hostId, device: current.device, pairedAt: this.#deps.now() });
  }

  /** Clock tick: the 5-minute window applies until approval. */
  tick(): PairingStage {
    const s = this.#stage;
    if ((s.stage === "scanned" || s.stage === "comparing") && this.#expired(s.invitation)) {
      return this.#set({ stage: "failed", reason: "expired" });
    }
    return s;
  }

  /** Host revoked this device (DEVICE.REVOKED or a connect refusal). */
  markRevoked(): PairingStage {
    const s = this.#stage;
    if (s.stage !== "paired") return s;
    return this.#set({ stage: "revoked", hostId: s.hostId, at: this.#deps.now() });
  }

  /** Start over (always a fresh scan + fresh code). */
  reset(): PairingStage {
    return this.#set({ stage: "idle" });
  }

  #expired(invitation: PairingInvitation): boolean {
    return this.#deps.now() >= invitation.expiresAt;
  }

  #set(stage: PairingStage): PairingStage {
    this.#stage = stage;
    for (const listener of [...this.#listeners]) listener(stage);
    return stage;
  }
}
