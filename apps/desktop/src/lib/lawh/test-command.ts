/**
 * A test command card's suggested commands (`subject.candidates`, argument lists found from
 * the project's files), as the text a person reads and edits. The daemon splits the text the
 * same way (quotes group words; nothing is expanded).
 */
export function commandCandidates(raw: unknown): string[] {
  if (!Array.isArray(raw)) return [];
  const out: string[] = [];
  for (const item of raw) {
    if (!Array.isArray(item) || item.length === 0 || !item.every((a) => typeof a === "string")) continue;
    const text = commandText(item as string[]);
    if (text && !out.includes(text)) out.push(text);
  }
  return out;
}

/** One argument list as typed text, quoting an argument only when it needs it. */
export function commandText(argv: string[]): string {
  return argv.map((a) => (/^[A-Za-z0-9_\-.,:/=@+%]+$/.test(a) ? a : `'${a.replaceAll("'", `'\\''`)}'`)).join(" ");
}
