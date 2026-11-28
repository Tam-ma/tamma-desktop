/**
 * Contract package version and wire constants.
 *
 * Versioning policy (semver applied to the wire, not to the TypeScript API):
 * - MAJOR: any change that can make a previously valid payload invalid, or change
 *   its meaning (removed/renamed field, tightened constraint, new required field,
 *   new enum member a strict consumer would reject). Peers MUST fail closed on a
 *   major mismatch during the IPC handshake, before any effect executes.
 * - MINOR: additive, backwards-compatible changes (new optional field, new schema).
 *   Peers negotiate down to the lower minor.
 * - PATCH: documentation, fixtures and validator bug fixes with no wire change.
 */
export const CONTRACTS_PACKAGE_NAME = "@tamma/document-contracts" as const;

export const CONTRACTS_VERSION = { major: 1, minor: 0, patch: 0 } as const;

export const CONTRACTS_VERSION_STRING =
  `${CONTRACTS_VERSION.major}.${CONTRACTS_VERSION.minor}.${CONTRACTS_VERSION.patch}` as const;

/** JSON Schema dialect used for every emitted schema file. */
export const JSON_SCHEMA_DIALECT = "https://json-schema.org/draft/2020-12/schema" as const;

/** `$id` prefix for emitted schemas. URNs avoid binding the contract to a hosting domain. */
export const SCHEMA_ID_PREFIX = `urn:tamma:document-contracts:v${CONTRACTS_VERSION.major}:` as const;

/** Local IPC frame cap shared with D2-1 framing (PRODUCT-SPEC §5). */
export const MAX_IPC_FRAME_BYTES = 1_048_576;

/** Upper bound for a single event payload, well below the frame cap. */
export const MAX_EVENT_PAYLOAD_BYTES = 262_144;

/** Maximum events per replay/query page (EVENT-SOURCING §2). */
export const MAX_REPLAY_PAGE_EVENTS = 128;

/** Largest positive signed 64-bit integer, the SQLite `seq` ceiling. */
export const MAX_SEQ = 9_223_372_036_854_775_807n;
