/**
 * The E2EE command channel used on every route (LAN, Tailscale, relay): the
 * envelope is encrypted on the phone, wrapped in the relay's opaque frame
 * envelope (routing header only), DPoP-signed, and written to the active
 * route. The relay and any discovery network see the routing header — never
 * the command.
 *
 * `FrameCipher` is the D7-2 Noise/XChaCha20-Poly1305 session on device; tests
 * inject a WebCrypto AEAD. The routing header is bound as associated data so
 * a frame cannot be re-routed without failing authentication.
 */

import { COMMAND_SPECS, type CommandEnvelope, type CommandReceipt, type SendOutcome } from "../commands/kinds";
import type { CommandChannel, DeviceIdentity } from "../commands/client";
import { createDpopProof, type DpopSigner } from "../commands/dpop";
import { fromUtf8, utf8 } from "../core/bytes";
import { MAX_FRAME_BYTES, PROTOCOL_VERSION, encodeEnvelope, type FrameHeader, type HoldReceipt } from "../contracts/relay";

export interface FrameCipher {
  seal(plaintext: Uint8Array, associatedData: Uint8Array): Promise<Uint8Array>;
  open(ciphertext: Uint8Array, associatedData: Uint8Array): Promise<Uint8Array>;
}

/** What a route returns for one request frame. */
export type FrameReply =
  | { readonly kind: "frame"; readonly header: FrameHeader; readonly ciphertext: Uint8Array }
  | { readonly kind: "hold"; readonly hold: HoldReceipt }
  | { readonly kind: "unreachable"; readonly reason: string };

export interface FrameTransport {
  /** The URL the DPoP proof binds to (route/session specific). */
  readonly endpointUrl: string;
  request(frame: Uint8Array, dpopProof: string): Promise<FrameReply>;
}

export class FrameTooLargeError extends Error {
  constructor(readonly bytes: number) {
    super(`sealed frame is ${bytes} bytes; the relay limit is ${MAX_FRAME_BYTES}`);
    this.name = "FrameTooLargeError";
  }
}

export interface SealedChannelDeps {
  readonly identity: DeviceIdentity;
  readonly cipher: FrameCipher;
  readonly signer: DpopSigner;
  readonly transport: () => FrameTransport | null;
  readonly newId: () => string;
  readonly now: () => number;
}

export function headerFor(envelope: CommandEnvelope): FrameHeader {
  const spec = COMMAND_SPECS[envelope.kind];
  return {
    v: PROTOCOL_VERSION,
    hostId: envelope.hostId,
    deviceId: envelope.deviceId,
    frameType: spec.frameType,
    holdable: spec.holdable,
    commandId: envelope.commandId,
  };
}

/** Encrypt + frame a command. Refuses up front (no silent failure after send) when over 1 MiB. */
export async function sealCommand(envelope: CommandEnvelope, cipher: FrameCipher): Promise<Uint8Array> {
  const header = headerFor(envelope);
  const aad = utf8(JSON.stringify(header));
  const ciphertext = await cipher.seal(utf8(JSON.stringify(envelope)), aad);
  const frame = encodeEnvelope(header, ciphertext);
  if (frame.byteLength > MAX_FRAME_BYTES) throw new FrameTooLargeError(frame.byteLength);
  return frame;
}

export class SealedFrameChannel implements CommandChannel {
  readonly #deps: SealedChannelDeps;

  constructor(deps: SealedChannelDeps) {
    this.#deps = deps;
  }

  async send(envelope: CommandEnvelope): Promise<SendOutcome> {
    const transport = this.#deps.transport();
    if (!transport) return { kind: "unreachable", reason: "offline" };
    const frame = await sealCommand(envelope, this.#deps.cipher);
    const proof = await createDpopProof(this.#deps.signer, {
      method: "POST",
      url: transport.endpointUrl,
      nowMs: this.#deps.now(),
      jti: this.#deps.newId(),
    });
    const reply = await transport.request(frame, proof);
    if (reply.kind === "unreachable") return reply;
    if (reply.kind === "hold") return { kind: "held", hold: reply.hold };
    if (reply.header.commandId !== envelope.commandId || reply.header.hostId !== envelope.hostId) {
      return { kind: "unreachable", reason: "reply routing mismatch" };
    }
    const plaintext = await this.#deps.cipher.open(reply.ciphertext, utf8(JSON.stringify(reply.header)));
    const receipt = JSON.parse(fromUtf8(plaintext)) as CommandReceipt;
    if (receipt.commandId !== envelope.commandId) return { kind: "unreachable", reason: "receipt for another command" };
    return { kind: "receipt", receipt };
  }
}
