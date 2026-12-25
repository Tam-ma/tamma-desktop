/**
 * The clarity check's open questions on a clarification task (`subject.questions`), so the
 * person can answer each one. Answers go back with `task.respond` as `accept` + `answers`.
 */
export interface ClarificationQuestion {
  id: string;
  text: string;
  impact: string | null;
  /** Behaviour nobody decided (#1267): the person keeps what was built or takes the other reading. */
  readings?: ClarificationReadings;
}

export interface ClarificationReadings {
  built: string;
  other: string;
  when: string;
  builtResult: string;
  otherResult: string;
  avoided: string[];
}

/** The answers that choose a reading; any other text is the person's own. */
export const KEEP_BUILT = "keep";
export const OTHER_READING = "other";

function readings(q: Record<string, unknown>): ClarificationReadings | null {
  const s = (v: unknown): string => (typeof v === "string" ? v.trim() : "");
  const built = s(q["built"]);
  const other = s(q["other"]);
  if (!built || !other) return null;
  const example = q["example"] && typeof q["example"] === "object" ? (q["example"] as Record<string, unknown>) : {};
  const avoided = Array.isArray(q["avoided"]) ? q["avoided"].map(s).filter(Boolean) : [];
  return {
    built,
    other,
    when: s(example["when"]),
    builtResult: s(example["built"]),
    otherResult: s(example["other"]),
    avoided,
  };
}

export function clarificationQuestions(subject: unknown): ClarificationQuestion[] {
  if (!subject || typeof subject !== "object" || Array.isArray(subject)) return [];
  const raw = (subject as Record<string, unknown>)["questions"];
  if (!Array.isArray(raw)) return [];
  const out: ClarificationQuestion[] = [];
  for (const item of raw) {
    if (!item || typeof item !== "object" || Array.isArray(item)) continue;
    const q = item as Record<string, unknown>;
    const id = typeof q["questionId"] === "string" ? q["questionId"].trim() : "";
    const text = typeof q["question"] === "string" ? q["question"].trim() : "";
    if (!id || !text) continue;
    const both = readings(q);
    out.push({ id, text, impact: typeof q["impact"] === "string" ? q["impact"] : null, ...(both ? { readings: both } : {}) });
  }
  return out;
}
