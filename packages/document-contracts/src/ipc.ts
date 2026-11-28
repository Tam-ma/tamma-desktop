import { z } from "zod";
import { StableId, Uuid, violation } from "./common.js";
import { CONTRACTS_PACKAGE_NAME, CONTRACTS_VERSION, MAX_IPC_FRAME_BYTES } from "./version.js";
import { toViolations, type Violation } from "./validate.js";

/*
 * Versioned IPC capability negotiation (`daemon.hello`) between tammad and its
 * clients (tamma-cli, Desktop, Mobile, Orchestrator) — D2-1 AC3 / D2-5 AC3–4.
 *
 * Fail-closed rule: an incompatible MAJOR (protocol or contracts), a missing
 * required capability, or a malformed hello is rejected during the handshake,
 * before any request is routed or any effect executes.
 *
 * Major detection deliberately does NOT depend on the full hello shape: a
 * future-major client may send fields this version does not know. The minimal
 * `HelloVersionProbe` (`protocol.major`, `contracts.major`) is frozen across
 * every major so an old daemon reports MAJOR_MISMATCH rather than MALFORMED.
 */

export const IPC_PROTOCOL_NAME = "tamma-ipc" as const;
export const IPC_PROTOCOL_VERSION = { major: 1, minor: 0 } as const;

const Major = z.number().int().min(1).max(65535);
const Minor = z.number().int().min(0).max(65535);
export const VersionPair = z.strictObject({ major: Major, minor: Minor });

/** Capability identifiers such as `event.query`, `replay.stateAt`, `pty.stream`. */
export const CapabilityId = z
  .string()
  .max(96)
  .regex(/^[a-z][A-Za-z0-9]*(\.[a-z][A-Za-z0-9_-]*)+$/, "capabilities are dotted lowerCamel identifiers");

export const IpcEncoding = z.enum(["json", "cbor"]);

export const ClientHello = z
  .strictObject({
    method: z.literal("daemon.hello"),
    protocol: z.strictObject({ name: z.literal(IPC_PROTOCOL_NAME), major: Major, minor: Minor }),
    contracts: z.strictObject({ name: z.literal(CONTRACTS_PACKAGE_NAME), major: Major, minor: Minor }),
    client: z.strictObject({
      kind: z.enum(["cli", "desktop", "mobile", "orchestrator", "saas", "test"]),
      version: z.string().regex(/^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?$/, "must be semver"),
      instanceId: Uuid,
      processId: z.number().int().min(1).optional(),
    }),
    encodings: z.array(IpcEncoding).min(1).max(2),
    maxFrameBytes: z.number().int().min(1024).max(MAX_IPC_FRAME_BYTES),
    requiredCapabilities: z.array(CapabilityId).max(256),
    optionalCapabilities: z.array(CapabilityId).max(256),
  })
  .superRefine((hello, ctx) => {
    if (new Set(hello.encodings).size !== hello.encodings.length) {
      violation(ctx, "IPC.HELLO.DUPLICATE_ENCODING", "encodings must be unique", ["encodings"]);
    }
    const required = new Set(hello.requiredCapabilities);
    if (required.size !== hello.requiredCapabilities.length) {
      violation(ctx, "IPC.HELLO.DUPLICATE_CAPABILITY", "requiredCapabilities must be unique", ["requiredCapabilities"]);
    }
    hello.optionalCapabilities.forEach((c, i) => {
      if (required.has(c)) {
        violation(ctx, "IPC.HELLO.CAPABILITY_REQUIRED_AND_OPTIONAL", `'${c}' is both required and optional`, ["optionalCapabilities", i]);
      }
    });
  });
export type ClientHello = z.infer<typeof ClientHello>;

export const IPC_REJECTION_CODES = [
  "IPC.HELLO.MALFORMED",
  "IPC.PROTOCOL.MAJOR_MISMATCH",
  "IPC.CONTRACT.MAJOR_MISMATCH",
  "IPC.ENCODING.UNSUPPORTED",
  "IPC.CAPABILITY.MISSING",
] as const;
export type IpcRejectionCode = (typeof IPC_REJECTION_CODES)[number];

export const ServerHello = z.discriminatedUnion("outcome", [
  z.strictObject({
    outcome: z.literal("accepted"),
    protocol: VersionPair,
    contracts: VersionPair,
    encoding: IpcEncoding,
    maxFrameBytes: z.number().int().min(1024).max(MAX_IPC_FRAME_BYTES),
    capabilities: z.array(CapabilityId).max(512),
    daemon: z.strictObject({ version: z.string().min(1).max(64), instanceId: StableId }),
  }),
  z.strictObject({
    outcome: z.literal("rejected"),
    error: z.strictObject({
      code: z.enum(IPC_REJECTION_CODES),
      message: z.string().min(1).max(2000),
      server: z.strictObject({ protocol: VersionPair, contracts: VersionPair }),
      missingCapabilities: z.array(CapabilityId).min(1).max(256).optional(),
      violations: z
        .array(
          z.strictObject({
            code: z.string().min(1).max(128),
            pointer: z.string().max(1024),
            message: z.string().max(2000),
            repairable: z.boolean(),
          }),
        )
        .max(64)
        .optional(),
    }),
  }),
]);
export type ServerHello = z.infer<typeof ServerHello>;

/** What the daemon supports; the input to `negotiate`. */
export const ServerProfile = z.strictObject({
  protocol: VersionPair,
  contracts: VersionPair,
  encodings: z.array(IpcEncoding).min(1).max(2),
  maxFrameBytes: z.number().int().min(1024).max(MAX_IPC_FRAME_BYTES),
  capabilities: z.array(CapabilityId).max(512),
  daemon: z.strictObject({ version: z.string().min(1).max(64), instanceId: StableId }),
});
export type ServerProfile = z.infer<typeof ServerProfile>;

/** Frozen across all majors. Never add required fields here. */
export const HelloVersionProbe = z.looseObject({
  protocol: z.looseObject({ major: z.number().int() }),
  contracts: z.looseObject({ major: z.number().int() }).optional(),
});

export function defaultServerProfile(overrides: Partial<ServerProfile> = {}): ServerProfile {
  return {
    protocol: { ...IPC_PROTOCOL_VERSION },
    contracts: { major: CONTRACTS_VERSION.major, minor: CONTRACTS_VERSION.minor },
    encodings: ["json", "cbor"],
    maxFrameBytes: MAX_IPC_FRAME_BYTES,
    capabilities: [],
    daemon: { version: "0.0.0", instanceId: "tammad" },
    ...overrides,
  };
}

/**
 * Pure, deterministic handshake decision. Never throws: every failure becomes a
 * structured rejection so the transport can reply and close.
 */
export function negotiate(rawHello: unknown, server: ServerProfile): ServerHello {
  const serverVersions = { protocol: server.protocol, contracts: server.contracts };
  const reject = (
    code: IpcRejectionCode,
    message: string,
    extra: { missingCapabilities?: string[]; violations?: Violation[] } = {},
  ): ServerHello => ({ outcome: "rejected", error: { code, message, server: serverVersions, ...extra } });

  const probe = HelloVersionProbe.safeParse(rawHello);
  if (!probe.success) {
    return reject("IPC.HELLO.MALFORMED", "hello is missing protocol.major", {
      violations: toViolations(probe.error.issues).slice(0, 64),
    });
  }
  if (probe.data.protocol.major !== server.protocol.major) {
    return reject(
      "IPC.PROTOCOL.MAJOR_MISMATCH",
      `client protocol major ${probe.data.protocol.major} is incompatible with daemon major ${server.protocol.major}`,
    );
  }
  if (probe.data.contracts !== undefined && probe.data.contracts.major !== server.contracts.major) {
    return reject(
      "IPC.CONTRACT.MAJOR_MISMATCH",
      `client contracts major ${probe.data.contracts.major} is incompatible with daemon major ${server.contracts.major}`,
    );
  }

  const parsed = ClientHello.safeParse(rawHello);
  if (!parsed.success) {
    return reject("IPC.HELLO.MALFORMED", "hello does not match the negotiated protocol shape", {
      violations: toViolations(parsed.error.issues).slice(0, 64),
    });
  }
  const hello = parsed.data;

  const encoding = hello.encodings.find((e) => server.encodings.includes(e));
  if (encoding === undefined) {
    return reject("IPC.ENCODING.UNSUPPORTED", `none of [${hello.encodings.join(", ")}] is supported`);
  }

  const offered = new Set(server.capabilities);
  const missing = hello.requiredCapabilities.filter((c) => !offered.has(c)).sort();
  if (missing.length > 0) {
    return reject("IPC.CAPABILITY.MISSING", `daemon lacks required capabilities: ${missing.join(", ")}`, {
      missingCapabilities: missing,
    });
  }

  const granted = [...new Set([...hello.requiredCapabilities, ...hello.optionalCapabilities])]
    .filter((c) => offered.has(c))
    .sort();

  return {
    outcome: "accepted",
    protocol: { major: server.protocol.major, minor: Math.min(hello.protocol.minor, server.protocol.minor) },
    contracts: { major: server.contracts.major, minor: Math.min(hello.contracts.minor, server.contracts.minor) },
    encoding,
    maxFrameBytes: Math.min(hello.maxFrameBytes, server.maxFrameBytes),
    capabilities: granted,
    daemon: server.daemon,
  };
}

/**
 * Fail-closed compatibility check for any versioned payload or peer: same major
 * required; the peer may be on any minor.
 */
export function isContractCompatible(peer: { major: number; minor?: number }): boolean {
  return Number.isInteger(peer.major) && peer.major === CONTRACTS_VERSION.major;
}
