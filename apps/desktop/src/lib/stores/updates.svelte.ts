import { safeLocalStorage } from "../policy/storage";
import { openExternal } from "../shell/open-external";
import { Channel, invoke } from "@tauri-apps/api/core";

export interface Release {
  version: string;
  notes: string | null;
  manual: boolean;
}
type Phase = "idle" | "checking" | "current" | "available" | "downloading" | "ready" | "confirm" | "installing" | "error";

export const UPDATES_STORAGE_KEY = "tamma.desktop.updates.v1";
export const DAILY_CHECK_MS = 24 * 60 * 60 * 1000;
/** Short timer slice so wall-clock checks catch up promptly after computer sleep. */
export const WAKE_CHECK_MS = 15 * 60 * 1000;

interface PersistedUpdates {
  autoCheck: boolean;
  announcedVersion: string | null;
}

const DEFAULTS: PersistedUpdates = {
  autoCheck: true,
  announcedVersion: null,
};

function sanitize(raw: unknown): PersistedUpdates {
  const out: PersistedUpdates = { ...DEFAULTS };
  if (typeof raw !== "object" || raw === null) return out;
  const r = raw as Record<string, unknown>;
  if (typeof r["autoCheck"] === "boolean") out.autoCheck = r["autoCheck"];
  if (typeof r["announcedVersion"] === "string" && r["announcedVersion"].length > 0) {
    out.announcedVersion = r["announcedVersion"];
  }
  return out;
}

export class Updates {
  phase = $state<Phase>("idle");
  release = $state<Release | null>(null);
  percent = $state<number | null>(null);
  working = $state(0);
  failed = $state<"check" | "download" | "install" | "link">("check");
  autoCheck = $state<boolean>(DEFAULTS.autoCheck);

  private announcedVersion: string | null = DEFAULTS.announcedVersion;
  private foundByPerson = false;
  private generation = 0;
  private autoInFlight: Promise<Release | null> | null = null;
  private nextCheckAt: number | null = null;
  private timer: ReturnType<typeof setTimeout> | null = null;
  private activeAuto = false;
  private onAvailable: ((release: Release) => void) | null = null;
  private stopActive: (() => void) | null = null;

  constructor(
    private readonly storage: Storage | null = safeLocalStorage(),
    private readonly now: () => number = Date.now,
  ) {
    this.load();
  }

  load(): void {
    let raw: unknown = null;
    try {
      const s = this.storage?.getItem(UPDATES_STORAGE_KEY);
      raw = s ? JSON.parse(s) : null;
    } catch {
      raw = null;
    }
    const p = sanitize(raw);
    this.autoCheck = p.autoCheck;
    this.announcedVersion = p.announcedVersion;
  }

  private save(): void {
    const payload: PersistedUpdates = {
      autoCheck: this.autoCheck,
      announcedVersion: this.announcedVersion,
    };
    try {
      this.storage?.setItem(UPDATES_STORAGE_KEY, JSON.stringify(payload));
    } catch {
      // Storage may be unavailable; setting still applies for this session.
    }
  }

  setAutoCheck(enabled: boolean): void {
    this.autoCheck = enabled;
    this.save();
    if (!this.activeAuto) return;
    if (!enabled) {
      this.clearTimer();
      return;
    }
    if (this.nextCheckAt === null || this.now() >= this.nextCheckAt) {
      void this.runScheduledCheck();
    } else {
      this.scheduleTimer();
    }
  }

  /**
   * Check once on app start and once a day while running (including after sleep past the
   * scheduled time). Never downloads or installs, and never disturbs user-initiated work.
   */
  startAutoCheck(onAvailable: (release: Release) => void): () => void {
    this.stopAutoCheck();
    this.activeAuto = true;
    this.onAvailable = onAvailable;

    const onWake = () => {
      if (!this.activeAuto || !this.autoCheck) return;
      if (this.nextCheckAt !== null && this.now() >= this.nextCheckAt) {
        void this.runScheduledCheck();
      }
    };
    const onVisibility = () => {
      if (typeof document !== "undefined" && document.visibilityState === "visible") onWake();
    };

    if (typeof window !== "undefined") {
      window.addEventListener("focus", onWake);
      window.addEventListener("online", onWake);
    }
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVisibility);
    }

    if (this.autoCheck) {
      void this.runScheduledCheck();
    }

    const stop = () => {
      if (this.stopActive === stop) {
        this.activeAuto = false;
        this.onAvailable = null;
        this.nextCheckAt = null;
        this.clearTimer();
        this.stopActive = null;
      }
      if (typeof window !== "undefined") {
        window.removeEventListener("focus", onWake);
        window.removeEventListener("online", onWake);
      }
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onVisibility);
      }
    };
    this.stopActive = stop;
    return stop;
  }

  stopAutoCheck(): void {
    this.stopActive?.();
  }

  private canAutoCheck(): boolean {
    if (!this.autoCheck || this.autoInFlight) return false;
    if (this.phase === "idle" || this.phase === "current") return true;
    if (this.phase === "available") return !this.foundByPerson;
    if (this.phase === "error") return this.failed === "check";
    return false;
  }

  private runScheduledCheck(): Promise<void> {
    if (!this.activeAuto || !this.autoCheck || this.autoInFlight) return Promise.resolve();
    this.nextCheckAt = this.now() + DAILY_CHECK_MS;
    this.scheduleTimer();
    return this.checkAutomatically();
  }

  private scheduleTimer(): void {
    this.clearTimer();
    if (!this.activeAuto || !this.autoCheck || this.nextCheckAt === null) return;
    const remaining = Math.max(0, this.nextCheckAt - this.now());
    const delay = Math.min(remaining, WAKE_CHECK_MS);
    this.timer = setTimeout(() => {
      this.timer = null;
      if (!this.activeAuto || !this.autoCheck || this.nextCheckAt === null) return;
      if (this.now() >= this.nextCheckAt) {
        void this.runScheduledCheck();
      } else {
        this.scheduleTimer();
      }
    }, delay);
  }

  private clearTimer(): void {
    if (this.timer !== null) {
      clearTimeout(this.timer);
      this.timer = null;
    }
  }

  async checkAutomatically(): Promise<void> {
    if (!this.canAutoCheck()) return;
    const gen = this.generation;
    const request = invoke<Release | null>("check_update");
    this.autoInFlight = request;
    try {
      const release = await request;
      if (gen !== this.generation || !this.autoCheck) return;
      if (this.phase === "available" && this.foundByPerson) return;
      if (["checking", "downloading", "ready", "confirm", "installing"].includes(this.phase)) return;
      if (this.phase === "error" && this.failed !== "check") return;

      if (!release) {
        if (this.phase === "available" && !this.foundByPerson) {
          this.release = null;
          this.phase = "idle";
        }
        return;
      }
      this.release = release;
      this.phase = "available";
      this.foundByPerson = false;
      if (release.version !== this.announcedVersion && this.onAvailable) {
        this.announcedVersion = release.version;
        this.save();
        this.onAvailable(release);
      }
    } catch {
      // Offline or feed error: stay silent and keep current panel state untouched.
    } finally {
      if (this.autoInFlight === request) this.autoInFlight = null;
    }
  }

  async check() {
    if (!["idle", "current", "available", "error"].includes(this.phase)) return;
    this.generation += 1;
    const gen = this.generation;
    this.phase = "checking";
    try {
      const release = await (this.autoInFlight ?? invoke<Release | null>("check_update"));
      if (gen !== this.generation) return;
      this.release = release;
      this.foundByPerson = Boolean(release);
      this.phase = this.release ? "available" : "current";
    } catch {
      if (gen !== this.generation) return;
      this.fail("check");
    }
  }

  async download() {
    if (this.phase !== "available") return;
    if (this.release?.manual) {
      try {
        await openExternal("https://github.com/Tam-ma/tamma-desktop/releases/latest");
      } catch {
        this.fail("link");
      }
      return;
    }
    this.generation += 1;
    this.phase = "downloading";
    this.percent = null;
    try {
      const progress = new Channel<number | null>();
      progress.onmessage = percent => { this.percent = percent; };
      await invoke("download_update", { progress });
      this.phase = "ready";
    } catch {
      this.fail("download");
    }
  }

  async install() {
    if (this.phase !== "ready" && this.phase !== "confirm") return;
    const confirmed = this.phase === "confirm";
    this.generation += 1;
    this.phase = "installing";
    try {
      const count = await invoke<number | null>("install_update", { confirmed });
      if (count !== null) {
        this.working = count;
        this.phase = "confirm";
      } else {
        await invoke("plugin:process|restart");
      }
    } catch {
      this.fail("install");
    }
  }

  private fail(action: typeof this.failed) {
    this.failed = action;
    this.phase = "error";
  }

  retry() {
    if (this.failed === "check") return this.check();
    if (this.failed === "install") {
      this.phase = "ready";
      return this.install();
    }
    this.phase = "available";
    return this.download();
  }
}

export const updates = new Updates();
