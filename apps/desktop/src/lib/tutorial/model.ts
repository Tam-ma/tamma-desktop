/**
 * The automation tutorial (action levels v2, §13): 12 screens, each with its own action, and
 * no skip. Nothing runs by itself until it is finished. The background service enforces that;
 * this file only decides what the screens show and when the next one may open.
 *
 * Every list of "runs by itself" and "asks you" (screens 3, 4, 5, 11 and 12) and the
 * always-ask list (screen 6) is built from the action matrix's levels, read through
 * [`loadTutorialMatrix`]. Only which actions to show as examples, and their plain names, live
 * here.
 */
import type { DaemonOp, TutorialTickWire } from "../ipc/daemon-ops";

/** The tutorial version this app shows. Must match the background service's. */
export const TUTORIAL_VERSION = 1;

/** The ticked statements, by screen. Their wording versions match the background service's. */
export const STATEMENTS = { 2: "ai-mistakes/1", 5: "default-75/1", 12: "turn-on/1" } as const;
export type TickScreen = keyof typeof STATEMENTS;
export const TICK_SCREENS: readonly TickScreen[] = [2, 5, 12];

/** What a screen needs from the person before the next one opens. */
export type ScreenAction = "continue" | "tick" | "slider" | "practice" | "override" | "choose";

export const SCREENS: readonly { n: number; action: ScreenAction }[] = [
  { n: 1, action: "continue" },
  { n: 2, action: "tick" },
  { n: 3, action: "continue" },
  { n: 4, action: "slider" },
  { n: 5, action: "tick" },
  { n: 6, action: "continue" },
  { n: 7, action: "practice" },
  { n: 8, action: "override" },
  { n: 9, action: "continue" },
  { n: 10, action: "continue" },
  { n: 11, action: "choose" },
  { n: 12, action: "tick" },
];

/**
 * The short update shown when a new tutorial version changes a "must confirm" point: the
 * three ticked screens and the level choice.
 */
export const UPDATE_SCREENS: readonly number[] = [2, 5, 11, 12];

/** The presets offered on screen 11 (the matrix's default is added if it is not one). */
export const PRESETS: readonly number[] = [0, 25, 50, 75, 100];

/** Actions shown by name in the lists. Their levels always come from the matrix. */
export const HIGHLIGHT_IDS = [
  "fs.read",
  "fs.read.toolchain",
  "fs.write",
  "git.commit",
  "test.run",
  "deps.add",
  "git.push",
  "forge.pr.create",
  "forge.pr.comment",
  "tracker.issue.comment",
  "tracker.issue.create",
  "tracker.issue.close",
  "deploy.dev",
  "deploy.qa",
  "shell.run",
  "message.send.team",
  "deploy.staging",
  "fs.read.outside",
  "git.release.publish",
  "forge.pr.review.approve",
  "forge.pr.merge.default",
  "deploy.production",
  "fs.write.outside",
] as const;
export type HighlightId = (typeof HIGHLIGHT_IDS)[number];

/** Screen 3's five examples. */
export const EXAMPLE_IDS: readonly HighlightId[] = ["fs.read", "fs.write", "git.commit", "git.push", "forge.pr.merge.default"];

/** Screen 4's short list under the slider. */
export const SLIDER_IDS: readonly HighlightId[] = [
  "fs.read",
  "fs.write",
  "git.commit",
  "git.push",
  "forge.pr.create",
  "deploy.qa",
  "forge.pr.merge.default",
  "deploy.production",
];

/** Screen 8's practice action: one that always asks. */
export const OVERRIDE_SAMPLE_ID: HighlightId = "deploy.production";

export interface MatrixAction {
  id: string;
  level: number;
  about: string;
  locked: boolean;
}

export interface TutorialMatrix {
  matrixVersion: number;
  dial: { min: number; max: number; default: number; never: number };
  actions: MatrixAction[];
}

interface Caller {
  call(op: DaemonOp): Promise<unknown>;
}

const isObj = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const isInt = (v: unknown): v is number => typeof v === "number" && Number.isInteger(v);

/** Checks the background service's `governance.tutorial.levels` reply. */
export function parseTutorialMatrix(raw: unknown): TutorialMatrix {
  const bad = () => new Error("The action levels could not be read.");
  if (!isObj(raw)) throw bad();
  const r = raw as { matrix_version?: unknown; dial?: unknown; actions?: unknown };
  if (!isObj(r.dial) || !Array.isArray(r.actions)) throw bad();
  const d = r.dial as { min?: unknown; max?: unknown; default?: unknown; never?: unknown };
  if (!isInt(d.min) || !isInt(d.max) || !isInt(d.default) || !isInt(d.never)) throw bad();
  const actions: MatrixAction[] = [];
  for (const item of r.actions) {
    if (!isObj(item)) throw bad();
    const a = item as { id?: unknown; level?: unknown; about?: unknown; locked?: unknown };
    if (typeof a.id !== "string" || !isInt(a.level) || typeof a.about !== "string") throw bad();
    actions.push({ id: a.id, level: a.level, about: a.about, locked: a.locked === true });
  }
  return {
    matrixVersion: isInt(r.matrix_version) ? r.matrix_version : 0,
    dial: { min: d.min, max: d.max, default: d.default, never: d.never },
    actions,
  };
}

/**
 * The one place the tutorial reads the action matrix. The background service answers from the
 * shipped matrix (a v2 fixture until the shipped one lands; see `tamma-workflows/src/tutorial.rs`).
 */
export async function loadTutorialMatrix(daemon: Caller): Promise<TutorialMatrix> {
  return parseTutorialMatrix(await daemon.call({ op: "governance_tutorial_levels" }));
}

export interface ListedAction {
  id: HighlightId;
  level: number;
}

/** The named actions from `ids` that the matrix knows, with its levels, lowest first. */
export function listed(matrix: TutorialMatrix, ids: readonly HighlightId[] = HIGHLIGHT_IDS): ListedAction[] {
  const rows: ListedAction[] = [];
  for (const id of ids) {
    const a = matrix.actions.find((x) => x.id === id);
    if (a) rows.push({ id, level: a.level });
  }
  return rows.sort((a, b) => a.level - b.level || ids.indexOf(a.id) - ids.indexOf(b.id));
}

/** Whether an action at `actionLevel` runs by itself at automation level `dial`. */
export function runsAt(actionLevel: number, dial: number, matrix: TutorialMatrix): boolean {
  return actionLevel < matrix.dial.never && actionLevel <= dial;
}

/** The two lists for one automation level: what runs by itself and what still asks. */
export function partition(matrix: TutorialMatrix, dial: number, ids: readonly HighlightId[] = HIGHLIGHT_IDS): { runs: ListedAction[]; asks: ListedAction[] } {
  const rows = listed(matrix, ids);
  return {
    runs: rows.filter((r) => runsAt(r.level, dial, matrix)),
    asks: rows.filter((r) => !runsAt(r.level, dial, matrix)),
  };
}

/**
 * An action's description from the matrix, in the app's words: the matrix calls the part of
 * Tamma that plans and hands out work by an internal name the app never shows.
 */
export function plainAbout(about: string): string {
  return about.replace(/\bthe orchestrator's\b/gi, "Tamma's").replace(/\bthe orchestrator\b/gi, "Tamma").replace(/\borchestrator\b/gi, "Tamma");
}

/** The actions that ask at every level, the locked ones first. */
export function alwaysAsk(matrix: TutorialMatrix): MatrixAction[] {
  return matrix.actions
    .filter((a) => a.level >= matrix.dial.never)
    .sort((a, b) => Number(b.locked) - Number(a.locked) || a.id.localeCompare(b.id));
}

/** The presets on screen 11, with the matrix's default among them. */
export function presets(matrix: TutorialMatrix): number[] {
  return [...new Set([...PRESETS, matrix.dial.default])].filter((p) => p >= matrix.dial.min && p <= matrix.dial.max).sort((a, b) => a - b);
}

/** What one preset adds over the preset below it. */
export function presetAdds(matrix: TutorialMatrix, preset: number): ListedAction[] {
  const all = presets(matrix);
  const below = all.filter((p) => p < preset).at(-1);
  return listed(matrix).filter((r) => runsAt(r.level, preset, matrix) && (below === undefined || !runsAt(r.level, below, matrix)));
}

/** The background service's `governance.tutorial.status` reply. */
export interface TutorialStatus {
  version: number;
  completed: boolean;
  needsUpdate: boolean;
  completedVersion: number | null;
  completedAt: string | null;
  level: number | null;
  automationPaused: boolean;
  savedTo: "account" | "this_computer";
}

export function parseTutorialStatus(raw: unknown): TutorialStatus {
  if (!isObj(raw)) throw new Error("The tutorial status could not be read.");
  const r = raw as {
    version?: unknown;
    completed?: unknown;
    needs_update?: unknown;
    completed_version?: unknown;
    completed_at?: unknown;
    level?: unknown;
    automation_paused?: unknown;
    saved_to?: unknown;
  };
  if (typeof r.completed !== "boolean") throw new Error("The tutorial status could not be read.");
  return {
    version: isInt(r.version) ? r.version : TUTORIAL_VERSION,
    completed: r.completed,
    needsUpdate: r.needs_update === true,
    completedVersion: isInt(r.completed_version) ? r.completed_version : null,
    completedAt: typeof r.completed_at === "string" ? r.completed_at : null,
    level: isInt(r.level) ? r.level : null,
    // Unknown means paused: the background service is the one that decides.
    automationPaused: r.automation_paused !== false,
    savedTo: r.saved_to === "account" ? "account" : "this_computer",
  };
}

/** What the person has done so far in one pass through the tutorial. */
export interface Progress {
  /** When each statement was ticked. */
  ticks: Partial<Record<TickScreen, string>>;
  sliderMoved: boolean;
  /** Screen 7: the answer given on each practice request, by request. */
  practice: Partial<Record<PracticeId, "approved" | "declined">>;
  /** Screen 8: the warning was opened, then closed without saving. */
  overrideSeen: boolean;
  level: number;
}

export function freshProgress(defaultLevel = 75): Progress {
  return { ticks: {}, sliderMoved: false, practice: {}, overrideSeen: false, level: defaultLevel };
}

/** Screen 7's two practice requests. One must be approved and the other declined. */
export const PRACTICE_IDS = ["push", "command"] as const;
export type PracticeId = (typeof PRACTICE_IDS)[number];

/** One request approved and a different one declined. */
export function practiceDone(answers: Progress["practice"]): boolean {
  const given = PRACTICE_IDS.map((id) => answers[id]);
  return given.includes("approved") && given.includes("declined");
}

/** Whether screen `n` has had its action, so the next one may open. */
export function canAdvance(n: number, p: Progress): boolean {
  const screen = SCREENS.find((s) => s.n === n);
  if (!screen) return false;
  switch (screen.action) {
    case "continue":
      return true;
    case "tick":
      return p.ticks[n as TickScreen] !== undefined;
    case "slider":
      return p.sliderMoved;
    case "practice":
      return practiceDone(p.practice);
    case "override":
      return p.overrideSeen;
    case "choose":
      return Number.isInteger(p.level);
  }
}

/** The ticks to record, or `null` while one is missing. */
export function ticksToRecord(p: Progress): TutorialTickWire[] | null {
  const out: TutorialTickWire[] = [];
  for (const screen of TICK_SCREENS) {
    const at = p.ticks[screen];
    if (at === undefined) return null;
    out.push({ screen, statement: STATEMENTS[screen], at });
  }
  return out;
}
