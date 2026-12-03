/**
 * The clarity check's open questions on a clarification task (`subject.questions`), so the
 * person can answer each one. Answers go back with `task.respond` as `accept` + `answers`.
 */
export interface ClarificationQuestion {
  id: string;
  text: string;
  impact: string | null;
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
    out.push({ id, text, impact: typeof q["impact"] === "string" ? q["impact"] : null });
  }
  return out;
}
