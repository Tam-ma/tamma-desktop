/**
 * Small subsequence fuzzy matcher for the command palette. Pure and
 * allocation-light so it can score every palette item on each keystroke.
 *
 * Score in (0, 1]: 0 means no match. Contiguous runs, word-boundary hits and
 * an early first match rank higher; an exact prefix wins outright.
 */
export function fuzzyScore(query: string, text: string): number {
  const q = query.trim().toLowerCase();
  if (q === "") return 1;
  const t = text.toLowerCase();
  if (t.startsWith(q)) return 1;
  let ti = 0;
  let score = 0;
  let run = 0;
  let first = -1;
  for (const ch of q) {
    if (ch === " ") {
      run = 0;
      continue;
    }
    const found = t.indexOf(ch, ti);
    if (found < 0) return 0;
    if (first < 0) first = found;
    const boundary = found === 0 || /[\s/·:._-]/.test(t.charAt(found - 1));
    run = found === ti && ti > 0 ? run + 1 : 0;
    score += 1 + run * 2 + (boundary ? 3 : 0);
    ti = found + 1;
  }
  const letters = q.replace(/\s/g, "").length;
  const max = letters * 6;
  const position = 1 - Math.min(first, 40) / 80;
  return Math.max(0.001, Math.min(0.999, (score / max) * 0.8 + position * 0.2));
}

/** Items matching `query`, best first (stable for ties). */
export function fuzzyFilter<T>(items: readonly T[], query: string, text: (item: T) => string): T[] {
  return items
    .map((item, i) => ({ item, i, s: fuzzyScore(query, text(item)) }))
    .filter((x) => x.s > 0)
    .sort((a, b) => b.s - a.s || a.i - b.i)
    .map((x) => x.item);
}
