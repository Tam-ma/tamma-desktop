import { toViolations, type ValidationResult } from "../validate.js";
import { checkExternalReferences, type DocumentReferenceSets } from "./external-refs.js";
import { DocumentEnvelope, getDocumentType, type DocumentBody, type DocumentTypeKey } from "./registry.js";

/**
 * Deterministic document validation: shape → semantic → caller reference sets.
 * Violations are stably ordered by JSON Pointer, then code.
 */
export function validateDocumentBody<K extends DocumentTypeKey>(
  type: K,
  input: unknown,
  refs: DocumentReferenceSets = {},
): ValidationResult<DocumentBody<K>> {
  const entry = getDocumentType(type);
  if (!entry) {
    return {
      ok: false,
      violations: [{ code: "DOCUMENT.UNKNOWN_TYPE", pointer: "", message: `unknown document type '${type}'`, repairable: false }],
    };
  }
  const parsed = entry.body.safeParse(input);
  if (!parsed.success) return { ok: false, violations: toViolations(parsed.error.issues) };
  const body = parsed.data as DocumentBody<K>;
  const external = checkExternalReferences(type, body, refs);
  return external.length > 0 ? { ok: false, violations: external } : { ok: true, value: body };
}

/** Validates a full envelope, including the canonical content digest and body reference sets. */
export function validateDocumentEnvelope(
  input: unknown,
  refs: DocumentReferenceSets = {},
): ValidationResult<DocumentEnvelope> {
  const parsed = DocumentEnvelope.safeParse(input);
  if (!parsed.success) return { ok: false, violations: toViolations(parsed.error.issues) };
  const envelope = parsed.data as DocumentEnvelope;
  const external = checkExternalReferences(envelope.documentType, envelope.body as never, refs).map((v) => ({
    ...v,
    pointer: `/body${v.pointer}`,
  }));
  return external.length > 0 ? { ok: false, violations: external } : { ok: true, value: envelope };
}
