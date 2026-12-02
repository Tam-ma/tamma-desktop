/**
 * The background service's `governance.tutorial.levels` reply, built from the same v2 matrix
 * fixture it reads (`crates/tamma-workflows/src/tutorial-matrix-v2.toml`), for tests and demo
 * mode. Reads only the simple `key = value` lines that fixture uses.
 */
import raw from "../../../../../crates/tamma-workflows/src/tutorial-matrix-v2.toml?raw";

interface Row { id: string; level: number; about: string; locked: boolean }

export function tutorialLevelsReply(): { matrix_version: number; dial: Record<string, number>; actions: Row[] } {
  const dial: Record<string, number> = {};
  const actions: Row[] = [];
  let version = 0;
  let section = "";
  let current: Partial<Row> | null = null;
  for (const line of raw.split("\n")) {
    const text = line.trim();
    if (!text || text.startsWith("#")) continue;
    if (text === "[[action]]") {
      if (current) actions.push({ locked: false, ...current } as Row);
      current = {};
      section = "action";
      continue;
    }
    if (text.startsWith("[")) {
      section = text.slice(1, -1);
      continue;
    }
    const eq = text.indexOf("=");
    const key = text.slice(0, eq).trim();
    const value = JSON.parse(text.slice(eq + 1).trim()) as string | number | boolean;
    if (section === "action" && current) (current as Record<string, unknown>)[key] = value;
    else if (section === "dial") dial[key] = value as number;
    else if (key === "version") version = value as number;
  }
  if (current) actions.push({ locked: false, ...current } as Row);
  return { matrix_version: version, dial, actions };
}
