/**
 * The background service's `governance.tutorial.levels` reply, for tests and demo mode. The
 * JSON is generated from the matrix the service reads, and a Rust test keeps it equal
 * (`crates/tamma-workflows/tests/tutorial_levels.rs`), so it never needs editing by hand.
 */
import levels from "./tutorial-levels.json";

interface Row { id: string; level: number; about: string; locked: boolean }

export function tutorialLevelsReply(): { matrix_version: number; dial: Record<string, number>; actions: Row[] } {
  return structuredClone(levels) as { matrix_version: number; dial: Record<string, number>; actions: Row[] };
}
