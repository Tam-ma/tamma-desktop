/**
 * Defensive normalizers for `tamma-lawh` RPC replies (`lawh.decisions`, `lawh.inbox`,
 * `lawh.decision_answer`). Daemon payloads are untrusted JSON; counts, `myVote`,
 * `revision`, `answerSeq` and settled status are read strictly from confirmed daemon data.
 */
import { arr, b, n, nOrNull, obj, s, sOrNull } from "../ipc/daemon-ops";
import type { DecisionOption, LawhDecision } from "../ipc/types";

const LAWH_STATUSES = new Set<NonNullable<LawhDecision["lawhStatus"]>>(["open", "answered", "stale", "withdrawn"]);

function toLawhStatus(v: unknown): NonNullable<LawhDecision["lawhStatus"]> {
  return typeof v === "string" && LAWH_STATUSES.has(v as NonNullable<LawhDecision["lawhStatus"]>)
    ? (v as NonNullable<LawhDecision["lawhStatus"]>)
    : "open";
}

function voteCounts(v: unknown): Record<string, number> {
  const raw = obj(v);
  const out: Record<string, number> = {};
  for (const [k, val] of Object.entries(raw)) {
    const count = nOrNull(val);
    if (count !== null && count >= 0) out[k] = Math.trunc(count);
  }
  return out;
}

/**
 * Normalizes one `tamma_lawh::Lawh::decision_view` object into a `LawhDecision`,
 * preserving UI-only metadata (`severity`, `url`, `contentUrl`, `decidedBy`, `at`)
 * from an existing entry when the view doesn't carry them.
 */
export function normalizeLawhDecision(raw: unknown, existing?: LawhDecision, now = Date.now()): LawhDecision | null {
  const o = obj(raw);
  const id = sOrNull(o["decisionId"]);
  if (!id) return null;

  const projectId = sOrNull(o["projectId"]) ?? existing?.projectId ?? "default";
  const lawhStatus = toLawhStatus(o["status"]);
  const revision = Math.max(1, Math.trunc(n(o["revision"], existing?.revision ?? 1)));
  const answerSeq = Math.max(0, Math.trunc(n(o["answerSeq"], existing?.answerSeq ?? 0)));
  const threshold = Math.max(1, Math.trunc(n(o["threshold"], existing?.quorum ?? 1)));
  const votes = voteCounts(o["votes"]);

  const wording = obj(o["wording"]);
  const rawOptions = arr(wording["options"]);
  const options: DecisionOption[] = rawOptions.length
    ? rawOptions.flatMap((entry): DecisionOption[] => {
        const opt = obj(entry);
        const optId = sOrNull(opt["id"]);
        const label = sOrNull(opt["label"]);
        if (!optId || !label) return [];
        const detail = sOrNull(opt["detail"]);
        return [
          {
            id: optId,
            label,
            votes: votes[optId] ?? 0,
            recommended: b(opt["recommended"]),
            ...(detail ? { detail } : {}),
          },
        ];
      })
    : (existing?.options ?? []).map((opt) => ({
        ...opt,
        votes: Object.hasOwn(votes, opt.id) ? votes[opt.id]! : opt.votes,
      }));

  const effectiveOption = sOrNull(o["effectiveOption"]);
  const effectiveRevision = nOrNull(o["effectiveRevision"]);
  const settledCurrent =
    lawhStatus === "answered" &&
    effectiveOption !== null &&
    (effectiveRevision === null || Math.trunc(effectiveRevision) === revision);

  const lockedOption = settledCurrent ? effectiveOption : null;
  const status: LawhDecision["status"] = settledCurrent || lawhStatus === "withdrawn" ? "decided" : "pending";
  const myVote = sOrNull(o["myVote"]);
  const title = sOrNull(wording["question"]) ?? existing?.title ?? sOrNull(o["key"]) ?? id;
  const wordingContext = sOrNull(wording["context"]);
  const pageId = sOrNull(o["pageId"]) ?? existing?.pageId;
  const key = sOrNull(o["key"]) ?? existing?.key;

  return {
    id,
    projectId,
    title,
    summary: existing?.summary ?? "",
    url: existing?.url ?? "",
    status,
    at: existing?.at ?? now,
    severity: existing?.severity ?? "normal",
    options,
    myVote,
    lockedOption,
    contentUrl: existing?.contentUrl ?? null,
    quorum: threshold,
    decidedBy: existing?.decidedBy ?? null,
    context: wordingContext ?? existing?.context ?? null,
    revision,
    answerSeq,
    lawhStatus,
    ...(pageId ? { pageId } : {}),
    ...(key ? { key } : {}),
    ...(existing?.workspace ? { workspace: existing.workspace } : {}),
  };
}

/** Normalizes a `lawh.decisions` (`{ decisions: [...] }`) or `lawh.inbox` (`{ items: [...] }`) reply. */
export function normalizeLawhDecisionList(raw: unknown, existing: readonly LawhDecision[] = [], now = Date.now()): LawhDecision[] {
  const o = obj(raw);
  const rows = Array.isArray(o["decisions"]) ? o["decisions"] : arr(o["items"]);
  const byId = new Map(existing.map((d) => [d.id, d]));
  const out: LawhDecision[] = [];
  for (const row of rows) {
    const id = s(obj(row)["decisionId"]);
    const normalized = normalizeLawhDecision(row, id ? byId.get(id) : undefined, now);
    if (normalized) out.push(normalized);
  }
  return out;
}
