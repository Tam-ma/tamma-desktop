import type { z } from "zod";

/**
 * A single validation failure with a stable code and RFC 6901 JSON Pointer.
 * `repairable` tells a produce/validate repair ring whether a model retry can
 * plausibly fix it (EVENT-SOURCING §3–4).
 */
export interface Violation {
  code: string;
  pointer: string;
  message: string;
  repairable: boolean;
}

export type ValidationResult<T> = { ok: true; value: T } | { ok: false; violations: Violation[] };

/** RFC 6901 JSON Pointer for a zod issue path. */
export function toJsonPointer(path: readonly PropertyKey[]): string {
  return path.map((seg) => `/${String(seg).replace(/~/g, "~0").replace(/\//g, "~1")}`).join("");
}

const SHAPE_CODES: Record<string, string> = {
  invalid_type: "SHAPE.INVALID_TYPE",
  invalid_value: "SHAPE.INVALID_VALUE",
  invalid_format: "SHAPE.INVALID_FORMAT",
  invalid_union: "SHAPE.INVALID_UNION",
  invalid_key: "SHAPE.INVALID_KEY",
  invalid_element: "SHAPE.INVALID_ELEMENT",
  unrecognized_keys: "SHAPE.UNRECOGNIZED_KEYS",
  too_small: "SHAPE.TOO_SMALL",
  too_big: "SHAPE.TOO_BIG",
  not_multiple_of: "SHAPE.NOT_MULTIPLE_OF",
};

/** Maps zod issues to violations with deterministic ordering (pointer, code, message). */
export function toViolations(issues: readonly z.core.$ZodIssue[]): Violation[] {
  return issues
    .map((issue): Violation => {
      if (issue.code === "custom") {
        const params = (issue.params ?? {}) as { code?: string; repairable?: boolean };
        return {
          code: params.code ?? "SEMANTIC.CUSTOM",
          pointer: toJsonPointer(issue.path),
          message: issue.message,
          repairable: params.repairable ?? true,
        };
      }
      return {
        code: SHAPE_CODES[issue.code] ?? `SHAPE.${issue.code.toUpperCase()}`,
        pointer: toJsonPointer(issue.path),
        message: issue.message,
        repairable: true,
      };
    })
    .sort((a, b) => cmp(a.pointer, b.pointer) || cmp(a.code, b.code) || cmp(a.message, b.message));
}

function cmp(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

/** Parses `input` with `schema`, returning stable violations instead of throwing. */
export function validateWith<S extends z.ZodType>(schema: S, input: unknown): ValidationResult<z.infer<S>> {
  const result = schema.safeParse(input);
  return result.success ? { ok: true, value: result.data } : { ok: false, violations: toViolations(result.error.issues) };
}
