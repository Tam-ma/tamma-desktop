/**
 * The automation tutorial's state for one app session: where the person is, what they have
 * done on each screen, and finishing it. Whether automation runs is decided by the background
 * service, never here; this only shows the screens and records the answers.
 */
import { i18n } from "../i18n/i18n.svelte";
import type { DaemonOp } from "../ipc/daemon-ops";
import {
  canAdvance,
  freshProgress,
  loadTutorialMatrix,
  parseTutorialStatus,
  SCREENS,
  ticksToRecord,
  TUTORIAL_VERSION,
  UPDATE_SCREENS,
  type PracticeId,
  type Progress,
  type TickScreen,
  type TutorialMatrix,
  type TutorialStatus,
} from "./model";

interface TutorialDaemon {
  call(op: DaemonOp): Promise<unknown>;
  /** Refreshes the shown automation level after finishing. */
  readAutonomy?(): Promise<number>;
}

interface Navigator {
  readonly view: string;
  openView(view: "tutorial"): void;
}

/**
 * `full`: the first time. `update`: a new version changed a point to confirm, so only those
 * screens are shown. `review`: reading it again after finishing; nothing is recorded.
 */
export type TutorialMode = "full" | "update" | "review";

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

export class AutomationTutorial {
  status = $state<TutorialStatus | null>(null);
  matrix = $state<TutorialMatrix | null>(null);
  matrixError = $state<string | null>(null);
  mode = $state<TutorialMode>("full");
  index = $state(0);
  progress = $state<Progress>(freshProgress());
  busy = $state(false);
  error = $state<string | null>(null);
  /** Set when this pass finished the tutorial (shows the "automation is on" screen). */
  finishedNow = $state(false);
  private autoOpened = false;

  constructor(
    private readonly daemon: TutorialDaemon,
    private readonly nav: Navigator,
    private readonly now: () => string = () => new Date().toISOString(),
  ) {}

  /** Automation is paused until the tutorial is finished (unknown counts as not shown yet). */
  get paused(): boolean {
    return this.status?.automationPaused ?? false;
  }

  get screens(): readonly number[] {
    return this.mode === "update" ? UPDATE_SCREENS : SCREENS.map((s) => s.n);
  }

  get screen(): number {
    return this.screens[Math.min(this.index, this.screens.length - 1)] ?? 1;
  }

  get isLast(): boolean {
    return this.index >= this.screens.length - 1;
  }

  /** Whether the current screen has had its action. Always true when reviewing. */
  get canAdvance(): boolean {
    return this.mode === "review" || canAdvance(this.screen, this.progress);
  }

  /** Reads whether the tutorial is finished. Never throws. */
  async refresh(): Promise<void> {
    try {
      this.status = parseTutorialStatus(await this.daemon.call({ op: "governance_tutorial_status" }));
    } catch {
      // Leave the last known status; the background service still keeps automation off.
    }
  }

  /** Reads the action levels the lists are built from. Never throws. */
  async loadMatrix(): Promise<void> {
    if (this.matrix) return;
    try {
      this.matrix = await loadTutorialMatrix(this.daemon);
      this.matrixError = null;
      if (this.mode !== "review" && !this.started()) this.progress = freshProgress(this.startingLevel(this.mode));
    } catch (e) {
      this.matrixError = errorText(e);
    }
  }

  /** Opens the tutorial in the mode the status calls for, keeping progress made this session. */
  open(): void {
    const mode: TutorialMode = this.status?.completed ? "review" : this.status?.needsUpdate ? "update" : "full";
    if (mode !== this.mode || mode === "review" || this.finishedNow) {
      this.mode = mode;
      this.index = 0;
      this.finishedNow = false;
      this.progress = freshProgress(this.startingLevel(mode));
    }
    this.error = null;
    void this.loadMatrix();
    if (this.nav.view !== "tutorial") this.nav.openView("tutorial");
  }

  /** On start, opens the tutorial once if automation is waiting for it and nothing else is open. */
  autoOpen(): void {
    if (this.autoOpened || !this.status || this.status.completed || this.nav.view !== "orc") return;
    this.autoOpened = true;
    this.open();
  }

  tick(screen: TickScreen, checked: boolean): void {
    if (this.mode === "review") return;
    const ticks = { ...this.progress.ticks };
    if (checked) ticks[screen] = this.now();
    else delete ticks[screen];
    this.progress = { ...this.progress, ticks };
  }

  moveSlider(): void {
    if (!this.progress.sliderMoved) this.progress = { ...this.progress, sliderMoved: true };
  }

  /** Screen 7: the answer on one practice request (a new answer replaces the old one). */
  answerPractice(id: PracticeId, answer: "approved" | "declined"): void {
    this.progress = { ...this.progress, practice: { ...this.progress.practice, [id]: answer } };
  }

  overrideClosed(): void {
    if (!this.progress.overrideSeen) this.progress = { ...this.progress, overrideSeen: true };
  }

  choose(level: number): void {
    if (this.mode === "review") return;
    this.progress = { ...this.progress, level };
  }

  next(): void {
    if (!this.canAdvance || this.isLast) return;
    this.index += 1;
  }

  back(): void {
    if (this.index > 0) this.index -= 1;
  }

  /** Records the ticks, the version and the chosen level, which turns automation on. */
  async finish(): Promise<boolean> {
    if (this.mode === "review" || this.busy) return false;
    const ticks = ticksToRecord(this.progress);
    if (!ticks) {
      this.error = i18n.t("tutorial.error.ticks");
      return false;
    }
    this.busy = true;
    this.error = null;
    try {
      const reply = await this.daemon.call({ op: "governance_tutorial_complete", version: TUTORIAL_VERSION, level: this.progress.level, ticks });
      const status = reply && typeof reply === "object" ? (reply as { status?: unknown }).status : undefined;
      this.status = parseTutorialStatus(status);
      this.finishedNow = true;
      await this.daemon.readAutonomy?.().catch(() => undefined);
      return true;
    } catch (e) {
      this.error = errorText(e);
      return false;
    } finally {
      this.busy = false;
    }
  }

  /**
   * The level screen 11 starts on: the default the first time, and the person's own level when
   * reviewing or confirming an update (an update never raises it by itself).
   */
  private startingLevel(mode: TutorialMode): number {
    const fallback = this.matrix?.dial.default ?? 75;
    return mode === "full" ? fallback : (this.status?.level ?? fallback);
  }

  private started(): boolean {
    const p = this.progress;
    return this.index > 0 || Object.keys(p.ticks).length > 0 || p.sliderMoved || p.overrideSeen || Object.keys(p.practice).length > 0;
  }
}
