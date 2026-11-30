/**
 * Readable diff preview for Edit / MultiEdit / Write / apply_patch tool
 * approvals. Relativizes absolute worktree/project paths so summaries never
 * expose machine or worktree directories, and computes a unified diff with
 * line-level truncation for compact approval cards.
 */

export interface PreviewDiffLine {
  kind: "hunk" | "ctx" | "add" | "del";
  text: string;
}

export interface EditFilePreview {
  path: string;
  action: "edit" | "write" | "delete";
  additions: number;
  deletions: number;
  lines: PreviewDiffLine[];
}

export interface EditApprovalPreview {
  files: EditFilePreview[];
  summaryPath: string;
  totalAdditions: number;
  totalDeletions: number;
  totalLines: number;
}

export interface RelativizeOptions {
  projectRoot?: string | null | undefined;
  projectName?: string | null | undefined;
  cwd?: string | null | undefined;
}

export const EDIT_PREVIEW_MAX_LINES = 12;

const MAX_LCS_CELLS = 200_000;
const PROJECT_MARKERS = [
  "src/",
  "test/",
  "tests/",
  "apps/",
  "crates/",
  "packages/",
  "lib/",
  "docs/",
  "scripts/",
  "public/",
  "cmd/",
  "pkg/",
  "internal/",
];

function normalizeSlashes(p: string): string {
  return p.replaceAll("\\", "/").replace(/\/+/g, "/");
}

function isAbsolutePath(p: string): boolean {
  return p.startsWith("/") || /^[A-Za-z]:\//.test(p);
}

function stripPrefix(path: string, prefix: string | null | undefined): string | null {
  if (!prefix) return null;
  const cleanPrefix = normalizeSlashes(prefix).replace(/\/+$/, "");
  if (!cleanPrefix) return null;
  const lowerPath = path.toLowerCase();
  const lowerPrefix = cleanPrefix.toLowerCase();
  if (lowerPath === lowerPrefix) return "";
  if (lowerPath.startsWith(`${lowerPrefix}/`)) {
    return path.slice(cleanPrefix.length + 1);
  }
  return null;
}

/**
 * Turns a tool's `file_path` (which may live inside a managed worktree or
 * project root) into a clean project-relative path. Never returns an absolute
 * worktree or host directory path.
 */
export function relativizeProjectPath(rawPath: string, opts: RelativizeOptions = {}): string {
  const norm = normalizeSlashes(rawPath.trim());
  if (!norm) return "";
  if (!isAbsolutePath(norm)) {
    return norm.replace(/^(?:\.\/)+/, "");
  }

  const fromCwd = stripPrefix(norm, opts.cwd);
  if (fromCwd) return fromCwd;

  const fromRoot = stripPrefix(norm, opts.projectRoot);
  if (fromRoot) return fromRoot;

  // Tamma managed worktrees: `<TAMMA_HOME>/worktrees/<repo_id>/<workflow_id>/<rel>`
  // and similar worktree layouts (`/.t3/worktrees/<project>/<wt>/<rel>`).
  const wtMatch = /(?:^|\/)worktrees\/[^/]+\/[^/]+\/(.+)$/i.exec(norm);
  if (wtMatch?.[1]) return wtMatch[1];

  if (opts.projectName) {
    const cleanName = opts.projectName.trim().replaceAll("\\", "/").replace(/^\/+|\/+$/g, "");
    if (cleanName) {
      const needle = `/${cleanName.toLowerCase()}/`;
      const idx = norm.toLowerCase().lastIndexOf(needle);
      if (idx >= 0) {
        const tail = norm.slice(idx + needle.length);
        if (tail) return tail;
      }
    }
  }

  // Strip any leading host directory up to a common project subdirectory marker.
  const lower = norm.toLowerCase();
  for (const marker of PROJECT_MARKERS) {
    const idx = lower.lastIndexOf(`/${marker}`);
    if (idx >= 0) {
      return norm.slice(idx + 1);
    }
  }

  // Last resort: basename only so absolute machine/worktree paths never leak.
  const segments = norm.split("/").filter(Boolean);
  return segments.at(-1) ?? norm;
}

function splitLines(text: string): string[] {
  if (text.length === 0) return [];
  const normalized = text.replace(/\r\n/g, "\n");
  const lines = normalized.split("\n");
  if (lines.length > 1 && lines.at(-1) === "") lines.pop();
  return lines;
}

interface RawOp {
  kind: "ctx" | "add" | "del";
  text: string;
  oldNo: number | null;
  newNo: number | null;
}

function diffOps(oldLines: string[], newLines: string[]): RawOp[] {
  // Trim common prefix and suffix first to keep DP small.
  let prefix = 0;
  const minLen = Math.min(oldLines.length, newLines.length);
  while (prefix < minLen && oldLines[prefix] === newLines[prefix]) prefix += 1;

  let suffix = 0;
  while (
    suffix < minLen - prefix &&
    oldLines[oldLines.length - 1 - suffix] === newLines[newLines.length - 1 - suffix]
  ) {
    suffix += 1;
  }

  const midOld = oldLines.slice(prefix, oldLines.length - suffix);
  const midNew = newLines.slice(prefix, newLines.length - suffix);

  const ops: RawOp[] = [];
  for (let i = 0; i < prefix; i++) {
    ops.push({ kind: "ctx", text: oldLines[i]!, oldNo: i + 1, newNo: i + 1 });
  }

  if (midOld.length * midNew.length <= MAX_LCS_CELLS) {
    const n = midOld.length;
    const m = midNew.length;
    const cols = m + 1;
    const dp = new Uint32Array((n + 1) * cols);
    for (let i = n - 1; i >= 0; i--) {
      for (let j = m - 1; j >= 0; j--) {
        if (midOld[i] === midNew[j]) {
          dp[i * cols + j] = dp[(i + 1) * cols + (j + 1)]! + 1;
        } else {
          const down = dp[(i + 1) * cols + j]!;
          const right = dp[i * cols + (j + 1)]!;
          dp[i * cols + j] = down >= right ? down : right;
        }
      }
    }
    let i = 0;
    let j = 0;
    while (i < n && j < m) {
      if (midOld[i] === midNew[j]) {
        ops.push({ kind: "ctx", text: midOld[i]!, oldNo: prefix + i + 1, newNo: prefix + j + 1 });
        i += 1;
        j += 1;
      } else if (dp[(i + 1) * cols + j]! >= dp[i * cols + (j + 1)]!) {
        ops.push({ kind: "del", text: midOld[i]!, oldNo: prefix + i + 1, newNo: null });
        i += 1;
      } else {
        ops.push({ kind: "add", text: midNew[j]!, oldNo: null, newNo: prefix + j + 1 });
        j += 1;
      }
    }
    while (i < n) {
      ops.push({ kind: "del", text: midOld[i]!, oldNo: prefix + i + 1, newNo: null });
      i += 1;
    }
    while (j < m) {
      ops.push({ kind: "add", text: midNew[j]!, oldNo: null, newNo: prefix + j + 1 });
      j += 1;
    }
  } else {
    for (let i = 0; i < midOld.length; i++) {
      ops.push({ kind: "del", text: midOld[i]!, oldNo: prefix + i + 1, newNo: null });
    }
    for (let j = 0; j < midNew.length; j++) {
      ops.push({ kind: "add", text: midNew[j]!, oldNo: null, newNo: prefix + j + 1 });
    }
  }

  const oldTailStart = oldLines.length - suffix;
  const newTailStart = newLines.length - suffix;
  for (let k = 0; k < suffix; k++) {
    ops.push({
      kind: "ctx",
      text: oldLines[oldTailStart + k]!,
      oldNo: oldTailStart + k + 1,
      newNo: newTailStart + k + 1,
    });
  }
  return ops;
}

/** Computes unified diff lines with context around edits. */
export function computeUnifiedDiff(oldText: string, newText: string, contextLines = 2): PreviewDiffLine[] {
  const oldLines = splitLines(oldText);
  const newLines = splitLines(newText);
  const ops = diffOps(oldLines, newLines);

  const changeIndices: number[] = [];
  for (let i = 0; i < ops.length; i++) {
    if (ops[i]!.kind !== "ctx") changeIndices.push(i);
  }
  if (changeIndices.length === 0) return [];

  // Merge contiguous change windows expanded by `contextLines`.
  const ranges: [number, number][] = [];
  for (const idx of changeIndices) {
    const start = Math.max(0, idx - contextLines);
    const end = Math.min(ops.length - 1, idx + contextLines);
    const prev = ranges.at(-1);
    if (prev && start <= prev[1] + 1) {
      prev[1] = Math.max(prev[1], end);
    } else {
      ranges.push([start, end]);
    }
  }

  const out: PreviewDiffLine[] = [];
  for (const [start, end] of ranges) {
    const slice = ops.slice(start, end + 1);
    const oldStart = slice.find((o) => o.oldNo !== null)?.oldNo ?? 1;
    const newStart = slice.find((o) => o.newNo !== null)?.newNo ?? 1;
    const oldCount = slice.filter((o) => o.kind !== "add").length;
    const newCount = slice.filter((o) => o.kind !== "del").length;
    out.push({ kind: "hunk", text: `@@ -${oldStart},${oldCount} +${newStart},${newCount} @@` });
    for (const op of slice) {
      out.push({ kind: op.kind, text: op.text });
    }
  }
  return out;
}

function finalizeFile(path: string, action: EditFilePreview["action"], lines: PreviewDiffLine[]): EditFilePreview {
  let additions = 0;
  let deletions = 0;
  for (const line of lines) {
    if (line.kind === "add") additions += 1;
    else if (line.kind === "del") deletions += 1;
  }
  return { path, action, additions, deletions, lines };
}

function finalizePreview(files: EditFilePreview[]): EditApprovalPreview | null {
  if (files.length === 0) return null;
  let totalAdditions = 0;
  let totalDeletions = 0;
  let totalLines = 0;
  for (const f of files) {
    totalAdditions += f.additions;
    totalDeletions += f.deletions;
    totalLines += f.lines.length;
  }
  const first = files[0]!.path;
  const summaryPath = files.length === 1 ? first : `${first} (+${files.length - 1} more)`;
  return { files, summaryPath, totalAdditions, totalDeletions, totalLines };
}

function parseCodexPatch(patch: string, opts: RelativizeOptions): EditFilePreview[] {
  const files: EditFilePreview[] = [];
  let current: { path: string; action: EditFilePreview["action"]; lines: PreviewDiffLine[] } | null = null;
  const flush = () => {
    if (current) files.push(finalizeFile(current.path, current.action, current.lines));
    current = null;
  };

  for (const rawLine of patch.replace(/\r\n/g, "\n").split("\n")) {
    if (rawLine.startsWith("*** Begin Patch") || rawLine.startsWith("*** End Patch")) continue;
    if (rawLine.startsWith("*** Update File: ")) {
      flush();
      const rawPath = rawLine.slice("*** Update File: ".length).trim();
      current = { path: relativizeProjectPath(rawPath, opts), action: "edit", lines: [] };
      continue;
    }
    if (rawLine.startsWith("*** Add File: ")) {
      flush();
      const rawPath = rawLine.slice("*** Add File: ".length).trim();
      current = { path: relativizeProjectPath(rawPath, opts), action: "write", lines: [] };
      continue;
    }
    if (rawLine.startsWith("*** Delete File: ")) {
      flush();
      const rawPath = rawLine.slice("*** Delete File: ".length).trim();
      current = { path: relativizeProjectPath(rawPath, opts), action: "delete", lines: [] };
      continue;
    }
    if (rawLine.startsWith("*** Move to: ")) {
      if (current) {
        current.path = relativizeProjectPath(rawLine.slice("*** Move to: ".length).trim(), opts);
      }
      continue;
    }
    if (!current) continue;
    if (rawLine.startsWith("@@")) {
      current.lines.push({ kind: "hunk", text: rawLine });
    } else if (rawLine.startsWith("+")) {
      current.lines.push({ kind: "add", text: rawLine.slice(1) });
    } else if (rawLine.startsWith("-")) {
      current.lines.push({ kind: "del", text: rawLine.slice(1) });
    } else if (rawLine.startsWith(" ")) {
      current.lines.push({ kind: "ctx", text: rawLine.slice(1) });
    }
  }
  flush();
  return files;
}

function cleanUnifiedDiffPath(raw: string, opts: RelativizeOptions): string {
  const trimmed = raw.trim().replace(/^"(.*)"$/, "$1");
  const unprefixed = trimmed.replace(/^[ab]\//, "");
  return relativizeProjectPath(unprefixed, opts);
}

function parseUnifiedPatch(patch: string, opts: RelativizeOptions): EditFilePreview[] {
  const files: EditFilePreview[] = [];
  let current: { path: string; action: EditFilePreview["action"]; lines: PreviewDiffLine[] } | null = null;
  let pendingOldPath: string | null = null;
  const flush = () => {
    if (current) files.push(finalizeFile(current.path, current.action, current.lines));
    current = null;
  };

  for (const rawLine of patch.replace(/\r\n/g, "\n").split("\n")) {
    if (rawLine.startsWith("diff --git ")) {
      flush();
      pendingOldPath = null;
      continue;
    }
    if (rawLine.startsWith("--- ")) {
      const pathPart = rawLine.slice(4).split("\t")[0] ?? "";
      pendingOldPath = pathPart.trim();
      continue;
    }
    if (rawLine.startsWith("+++ ")) {
      flush();
      const newPath = (rawLine.slice(4).split("\t")[0] ?? "").trim();
      const isDelete = newPath === "/dev/null";
      const isAdd = pendingOldPath === "/dev/null";
      const chosen = isDelete ? (pendingOldPath ?? newPath) : newPath;
      current = {
        path: cleanUnifiedDiffPath(chosen, opts),
        action: isDelete ? "delete" : isAdd ? "write" : "edit",
        lines: [],
      };
      pendingOldPath = null;
      continue;
    }
    if (!current) continue;
    if (rawLine.startsWith("@@")) {
      current.lines.push({ kind: "hunk", text: rawLine });
    } else if (rawLine.startsWith("+")) {
      current.lines.push({ kind: "add", text: rawLine.slice(1) });
    } else if (rawLine.startsWith("-")) {
      current.lines.push({ kind: "del", text: rawLine.slice(1) });
    } else if (rawLine.startsWith(" ")) {
      current.lines.push({ kind: "ctx", text: rawLine.slice(1) });
    }
  }
  flush();
  return files;
}

function parsePatchText(patch: string, opts: RelativizeOptions): EditFilePreview[] {
  if (patch.includes("*** Begin Patch") || patch.includes("*** Update File:") || patch.includes("*** Add File:") || patch.includes("*** Delete File:")) {
    return parseCodexPatch(patch, opts);
  }
  if (patch.includes("--- ") && patch.includes("+++ ")) {
    return parseUnifiedPatch(patch, opts);
  }
  return [];
}

function strField(obj: Record<string, unknown>, ...keys: string[]): string | null {
  for (const k of keys) {
    const v = obj[k];
    if (typeof v === "string") return v;
  }
  return null;
}

const EDIT_TOOL_RE = /^(edit|edit_file|multiedit|multi_edit|write|write_file|create_file|write_to_file|apply_patch|patch|str_replace|str_replace_editor|replace_file_content)$/i;

/**
 * Builds a structured edit/diff preview for Edit, MultiEdit, Write, and
 * apply_patch tool requests. Returns `null` for non-edit tools (e.g. Bash).
 */
export function buildEditApprovalPreview(
  toolName: string,
  input: unknown,
  opts: RelativizeOptions = {},
): EditApprovalPreview | null {
  if (input === null || input === undefined) return null;

  // Raw string patch (apply_patch)
  if (typeof input === "string") {
    const trimmed = input.trim();
    if (!trimmed) return null;
    if (trimmed.startsWith("{")) {
      try {
        const parsed: unknown = JSON.parse(trimmed);
        return buildEditApprovalPreview(toolName, parsed, opts);
      } catch {
        // Fall through to patch parsing.
      }
    }
    const files = parsePatchText(input, opts);
    return finalizePreview(files);
  }

  if (typeof input !== "object" || Array.isArray(input)) return null;
  const v = input as Record<string, unknown>;
  const mergedOpts: RelativizeOptions = {
    ...opts,
    cwd: typeof v["cwd"] === "string" ? v["cwd"] : opts.cwd,
  };

  // 1. apply_patch object shapes (`{ patch }`, `{ input }`, `{ diff }`)
  const patchText = strField(v, "patch", "diff") ?? (/^(apply_patch|patch)$/i.test(toolName) ? strField(v, "input") : null);
  if (patchText !== null) {
    const files = parsePatchText(patchText, mergedOpts);
    if (files.length > 0) return finalizePreview(files);
  }

  const rawPath = strField(v, "file_path", "path", "target_file", "TargetFile");
  const relPath = rawPath ? relativizeProjectPath(rawPath, mergedOpts) : null;

  // 2. MultiEdit shape: `{ file_path, edits: [{ old_string, new_string }] }`
  if (relPath && Array.isArray(v["edits"])) {
    const lines: PreviewDiffLine[] = [];
    for (let idx = 0; idx < v["edits"].length; idx++) {
      const rawEdit = v["edits"][idx];
      if (!rawEdit || typeof rawEdit !== "object" || Array.isArray(rawEdit)) continue;
      const e = rawEdit as Record<string, unknown>;
      const oldText = strField(e, "old_string", "old_text", "oldText", "TargetContent");
      const newText = strField(e, "new_string", "new_text", "newText", "ReplacementContent");
      if (oldText === null || newText === null) continue;
      const diff = computeUnifiedDiff(oldText, newText);
      if (diff.length > 0) {
        lines.push(...diff);
      }
    }
    if (lines.length > 0 || v["edits"].length > 0) {
      return finalizePreview([finalizeFile(relPath, "edit", lines)]);
    }
  }

  // 3. Single Edit shape: `{ file_path, old_string, new_string }`
  if (relPath) {
    const oldText = strField(v, "old_string", "old_text", "oldText", "TargetContent");
    const newText = strField(v, "new_string", "new_text", "newText", "ReplacementContent");
    if (oldText !== null && newText !== null) {
      const lines = computeUnifiedDiff(oldText, newText);
      return finalizePreview([finalizeFile(relPath, "edit", lines)]);
    }
  }

  // 4. Write shape: `{ file_path, content }`
  if (relPath) {
    const content = strField(v, "content", "contents", "text", "CodeContent");
    if (content !== null && (EDIT_TOOL_RE.test(toolName) || "content" in v || "contents" in v)) {
      const contentLines = splitLines(content);
      const lines: PreviewDiffLine[] = contentLines.map((line) => ({ kind: "add", text: line }));
      return finalizePreview([finalizeFile(relPath, "write", lines)]);
    }
  }

  return null;
}

export interface FlattenedPreviewRow {
  id: string;
  fileIndex: number;
  kind: "file" | "hunk" | "ctx" | "add" | "del";
  text: string;
  additions?: number;
  deletions?: number;
  action?: EditFilePreview["action"];
}

/** Flattens multi-file previews into a single sliceable list for truncation. */
export function flattenEditPreview(preview: EditApprovalPreview): FlattenedPreviewRow[] {
  const rows: FlattenedPreviewRow[] = [];
  const multiFile = preview.files.length > 1;
  preview.files.forEach((file, fileIndex) => {
    if (multiFile) {
      rows.push({
        id: `f-${fileIndex}`,
        fileIndex,
        kind: "file",
        text: file.path,
        additions: file.additions,
        deletions: file.deletions,
        action: file.action,
      });
    }
    file.lines.forEach((line, lineIndex) => {
      rows.push({
        id: `f-${fileIndex}-l-${lineIndex}`,
        fileIndex,
        kind: line.kind,
        text: line.text,
      });
    });
  });
  return rows;
}
