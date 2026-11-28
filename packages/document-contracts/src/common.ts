import { z } from "zod";
import { MAX_SEQ } from "./version.js";

/*
 * Shared wire primitives.
 *
 * Wire conventions (mirrored by Rust `serde(rename_all = "camelCase")`):
 * - Object keys are camelCase; enum values are the documented stable strings.
 * - Objects are closed (`additionalProperties: false`) unless documented otherwise.
 * - Timestamps are RFC 3339 UTC with a `Z` suffix.
 * - 64-bit sequence numbers travel as decimal strings to preserve JS precision.
 * - Regex patterns stay within the ECMA-262 / Rust `regex` common subset
 *   (no look-around, no back-references) so every consumer can enforce them.
 */

/** Stable, human-readable identifier (task IDs, window IDs, catalog keys...). */
export const StableId = z
  .string()
  .regex(/^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/, "must be a stable identifier");

/** Immutable account slug (`ProviderInstanceId`). Lowercase so case-fold collisions cannot occur. */
export const ProviderInstanceId = z
  .string()
  .regex(/^[a-z0-9][a-z0-9_-]{0,63}$/, "must be a lowercase provider instance slug");

const KNOWN_DRIVERS = [
  "claudeAgent",
  "codex",
  "antigravity",
  "opencode",
  "cursor",
  "gemini",
  "pi",
  "api",
  "openrouter",
  "ollama",
  "lmstudio",
] as const;

/** Stable integration key; ACP registry adapters use the namespaced `acpRegistry:<slug>` wire form. */
export const ProviderDriverKind = z.union([
  z.enum(KNOWN_DRIVERS),
  z.string().regex(/^acpRegistry:[a-z0-9][a-z0-9-]{0,63}$/, "must be acpRegistry:<slug>"),
]);

/** Provider model identifier such as `claude-opus-5-5` or `kimi-code/k3.1-pro`. */
export const ModelId = z
  .string()
  .regex(/^[A-Za-z0-9][A-Za-z0-9._/:@-]{0,127}$/, "must be a model identifier");

export const Uuid = z.uuid();
/** Commands use UUIDv7 independently of sequence ordering. */
export const UuidV7 = z.uuid({ version: "v7" });

/** RFC 3339 UTC timestamp (`Z` suffix required). */
export const UtcTimestamp = z.iso.datetime();

/** Committed event sequence number: positive signed 64-bit integer as a decimal string. */
export const Seq = z
  .string()
  .regex(/^[1-9][0-9]{0,18}$/, "must be a positive decimal sequence number")
  .superRefine((value, ctx) => {
    if (/^[1-9][0-9]{0,18}$/.test(value) && BigInt(value) > MAX_SEQ) {
      ctx.addIssue({
        code: "custom",
        message: "sequence number exceeds the signed 64-bit range",
        params: { code: "SEQ.OUT_OF_RANGE", repairable: false },
      });
    }
  });

/** Lowercase hex SHA-256 digest with algorithm prefix. */
export const Sha256Digest = z
  .string()
  .regex(/^sha256:[0-9a-f]{64}$/, "must be sha256:<64 lowercase hex>");

/** Probability / confidence / score in [0,1]. */
export const UnitScore = z.number().min(0).max(1);

/** Percentage in [0,100]. */
export const Percent = z.number().min(0).max(100);

export const NonEmptyText = (max: number) => z.string().min(1).max(max);

/*
 * One path segment: any run of characters except `/`, `\` and `:`, but never
 * exactly `..`. Written without look-around so Rust `regex` enforces it too.
 * Branches: `.` | `..` + 1 or more chars | `.` + non-dot... | non-dot...
 */
const PATH_SEGMENT = String.raw`(?:\.|\.\.[^/\\:]+|\.[^./\\:][^/\\:]*|[^./\\:][^/\\:]*)`;

/**
 * Repository-relative POSIX path, enforced entirely in the emitted JSON Schema so
 * that every consumer rejects the same inputs:
 * - no leading `/` (absolute) and no empty segments (`a//b`, trailing `/`);
 * - no `\` (Windows separators / UNC) and no `:` (drive letters such as `C:`,
 *   NTFS alternate data streams);
 * - no `..` segment (parent traversal).
 * This is a syntactic guard only: filesystem sinks must still resolve the path
 * against the worktree root and verify containment (symlinks can escape).
 */
export const RelativePath = z
  .string()
  .min(1)
  .max(1024)
  .regex(new RegExp(`^${PATH_SEGMENT}(?:/${PATH_SEGMENT})*$`), "must be a contained repository-relative path");

/** Reference to supporting evidence. */
export const EvidenceRef = z.strictObject({
  kind: z.enum(["file", "url", "event", "document", "commit", "issue", "log"]),
  ref: NonEmptyText(2048),
  lines: z
    .strictObject({ start: z.number().int().min(1), end: z.number().int().min(1) })
    .optional(),
});
export type EvidenceRef = z.infer<typeof EvidenceRef>;

/* ------------------------------------------------------------------------ */
/* Semantic-check helpers shared by the deterministic validators.            */
/* ------------------------------------------------------------------------ */

type Ctx = z.RefinementCtx;
type Path = (string | number)[];

/** Adds a semantic violation with a stable code. */
export function violation(ctx: Ctx, code: string, message: string, path: Path, repairable = true): void {
  ctx.addIssue({ code: "custom", message, path, params: { code, repairable } });
}

/** Flags every element whose key was already seen. Returns the set of keys. */
export function checkUnique<T>(
  ctx: Ctx,
  items: readonly T[],
  key: (item: T) => string,
  code: string,
  pathOf: (index: number) => Path,
): Set<string> {
  const seen = new Set<string>();
  items.forEach((item, i) => {
    const k = key(item);
    if (seen.has(k)) violation(ctx, code, `duplicate identifier '${k}'`, pathOf(i));
    seen.add(k);
  });
  return seen;
}

/** Flags references that are not in `known`. */
export function checkRefs(
  ctx: Ctx,
  refs: readonly string[],
  known: ReadonlySet<string>,
  code: string,
  pathOf: (index: number) => Path,
): void {
  refs.forEach((ref, i) => {
    if (!known.has(ref)) violation(ctx, code, `unresolved reference '${ref}'`, pathOf(i));
  });
}

/**
 * Detects dependency cycles with an iterative, deterministic DFS (nodes visited in
 * input order). Reports the first node of each discovered cycle once.
 */
export function findCycleNodes(nodes: readonly { id: string; dependsOn: readonly string[] }[]): string[] {
  const graph = new Map(nodes.map((n) => [n.id, n.dependsOn] as const));
  const state = new Map<string, 1 | 2>(); // 1 = on stack, 2 = done
  const cycleNodes: string[] = [];
  for (const start of nodes) {
    if (state.has(start.id)) continue;
    const stack: { id: string; next: number }[] = [{ id: start.id, next: 0 }];
    state.set(start.id, 1);
    while (stack.length > 0) {
      const frame = stack[stack.length - 1]!;
      const deps = graph.get(frame.id) ?? [];
      if (frame.next >= deps.length) {
        state.set(frame.id, 2);
        stack.pop();
        continue;
      }
      const dep = deps[frame.next++]!;
      if (!graph.has(dep)) continue; // unresolved refs are reported separately
      const s = state.get(dep);
      if (s === 1) {
        if (!cycleNodes.includes(dep)) cycleNodes.push(dep);
      } else if (s === undefined) {
        state.set(dep, 1);
        stack.push({ id: dep, next: 0 });
      }
    }
  }
  return cycleNodes;
}

/** Shared check for task graphs: unique IDs, resolvable deps, no self-deps, acyclic. */
export function checkTaskGraph(
  ctx: Ctx,
  tasks: readonly { id: string; dependsOn: readonly string[] }[],
  prefix: string,
  listKey: string,
): void {
  const ids = checkUnique(ctx, tasks, (t) => t.id, `${prefix}.DUPLICATE_TASK_ID`, (i) => [listKey, i, "id"]);
  tasks.forEach((t, i) => {
    checkRefs(ctx, t.dependsOn, ids, `${prefix}.UNRESOLVED_DEPENDENCY`, (j) => [listKey, i, "dependsOn", j]);
    if (t.dependsOn.includes(t.id)) {
      violation(ctx, `${prefix}.SELF_DEPENDENCY`, `task '${t.id}' depends on itself`, [listKey, i, "dependsOn"]);
    }
  });
  for (const id of findCycleNodes(tasks)) {
    const index = tasks.findIndex((t) => t.id === id);
    violation(ctx, `${prefix}.DEPENDENCY_CYCLE`, `dependency cycle through task '${id}'`, [listKey, index, "dependsOn"]);
  }
}

/** Checks that `rank` values are exactly 1..n in array order. */
export function checkContiguousRanks(
  ctx: Ctx,
  items: readonly { rank: number }[],
  code: string,
  listKey: string,
): void {
  items.forEach((item, i) => {
    if (item.rank !== i + 1) {
      violation(ctx, code, `expected rank ${i + 1} at position ${i}, found ${item.rank}`, [listKey, i, "rank"]);
    }
  });
}

/** True when UTC timestamp `a` is strictly earlier than `b` (string order is not time order). */
export function isBefore(a: string, b: string): boolean {
  return Date.parse(a) < Date.parse(b);
}
