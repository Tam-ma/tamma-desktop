/** The points on behaviour nobody decided in a run, as Tamma Desktop's own read returns them. */
import { i18n } from "../i18n/i18n.svelte";

export interface UndecidedPoint {
  id: string;
  text: string;
  built: string;
  other: string;
  state: string;
  reason: string;
  evidence: string;
  answer: string;
  decidedBy: string;
}

export function undecidedPoints(status: unknown): UndecidedPoint[] {
  const raw = status && typeof status === "object" ? (status as Record<string, unknown>)["undecided"] : null;
  if (!Array.isArray(raw)) return [];
  return raw.flatMap((item) => {
    if (!item || typeof item !== "object") return [];
    const o = item as Record<string, unknown>;
    const s = (key: string): string => (typeof o[key] === "string" ? (o[key] as string).trim() : "");
    const id = s("questionId");
    const text = s("question");
    if (!id || !text) return [];
    return [
      {
        id,
        text,
        built: s("built"),
        other: s("other"),
        state: s("state"),
        reason: s("reason"),
        evidence: s("evidence"),
        answer: s("answer"),
        decidedBy: s("decided_by"),
      },
    ];
  });
}

/** What became of a point, in one sentence. */
export function undecidedOutcome(p: UndecidedPoint): string {
  if (p.state === "kept") return i18n.t(p.decidedBy === "person" ? "undecided.keptByYou" : "undecided.keptByTamma");
  if (p.state === "changed") return i18n.t("undecided.changed", { text: p.answer });
  if (p.state === "listed") return i18n.t("undecided.listed");
  if (p.state === "dropped") {
    if (p.reason === "decided") return i18n.t("undecided.dropped.decided", { text: p.evidence });
    if (p.reason === "project") return i18n.t("undecided.dropped.project", { text: p.evidence });
    if (p.reason === "gone") return i18n.t("undecided.dropped.gone", { text: p.evidence });
    return i18n.t("undecided.dropped.unobservable", { text: p.evidence });
  }
  return i18n.t("undecided.open");
}
