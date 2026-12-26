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
/** Short timer slice so wall-clock checks catch up after sleep or retry a deferred notice/check. */
export const WAKE_CHECK_MS = 15 * 60 * 1000;

interface PersistedUpdates {
  autoCheck: boolean;
  announcedVersion: string | null;
}

function sanitize(raw: unknown): PersistedUpdates {
  const r = typeof raw === "object" && raw !== null ? (raw as Record<string, unknown>) : {};
  return {
    autoCheck: typeof r["autoCheck"] === "boolean" ? r["autoCheck"] : true,
    announcedVersion: typeof r["announcedVersion"] === "string" && r["announcedVersion"].length > 0 ? r["announcedVersion"] : null,
  };
}

export class Updates {
  phase = $state<Phase>("idle");
  release = $state<Release | null>(null);
  percent = $state<number | null>(null);
  working = $state(0);
  failed = $state<"check" | "download" | "install" | "link">("check");
  autoCheck = $state(true);

  private announcedVersion: string | null = null;
  private autoInFlight: Promise<Release | null> | null = null;
  private nextCheckAt: number | null = null;
  private retryOnOnline = false;
  private timer: ReturnType<typeof setTimeout> | null = null;
  private onAvailable: ((release: Release) => boolean) | null = null;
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
    try {
      this.storage?.setItem(UPDATES_STORAGE_KEY, JSON.stringify({ autoCheck: this.autoCheck, announcedVersion: this.announcedVersion }));
    } catch {
      // Storage may be unavailable; setting still applies for this session.
    }
  }

  setAutoCheck(enabled: boolean): void {
    this.autoCheck = enabled;
    this.save();
    if (!this.onAvailable) return;
    if (!enabled) return this.clearTimer();
    if (this.due()) void this.runScheduledCheck();
    else this.scheduleTimer();
  }

  /**
   * Check once on app start and once a day while running (catching up after sleep or clock
   * rollback, and retrying silently after offline failures). Never downloads or installs.
   */
  startAutoCheck(onAvailable: (release: Release) => boolean): () => void {
    this.stopAutoCheck();
    this.onAvailable = onAvailable;

    const onWake = () => {
      if (this.onAvailable && this.autoCheck && this.due()) void this.runScheduledCheck();
    };
    const onOnline = () => {
      if (this.onAvailable && this.autoCheck && (this.retryOnOnline || this.due())) void this.runScheduledCheck();
    };
    const onVisibility = () => {
      if (typeof document !== "undefined" && document.visibilityState === "visible") onWake();
    };

    if (typeof window !== "undefined") {
      window.addEventListener("focus", onWake);
      window.addEventListener("online", onOnline);
    }
    if (typeof document !== "undefined") document.addEventListener("visibilitychange", onVisibility);

    if (this.autoCheck) void this.runScheduledCheck();

    const stop = () => {
      if (this.stopActive === stop) {
        this.onAvailable = null;
        this.nextCheckAt = null;
        this.retryOnOnline = false;
        this.clearTimer();
        this.stopActive = null;
      }
      if (typeof window !== "undefined") {
        window.removeEventListener("focus", onWake);
        window.removeEventListener("online", onOnline);
      }
      if (typeof document !== "undefined") document.removeEventListener("visibilitychange", onVisibility);
    };
    this.stopActive = stop;
    return stop;
  }

  stopAutoCheck(): void {
    this.stopActive?.();
  }

  private canAutoCheckPhase(): boolean {
    return this.phase === "idle" || this.phase === "current" || this.phase === "available"
      || (this.phase === "error" && this.failed === "check");
  }

  private due(): boolean {
    if (this.nextCheckAt === null) return true;
    const now = this.now();
    return now >= this.nextCheckAt || this.nextCheckAt - now > DAILY_CHECK_MS;
  }

  private announce(): void {
    if (!this.onAvailable || !this.autoCheck) return;
    if (this.phase !== "available" || !this.release || this.release.version === this.announcedVersion) return;
    if (this.onAvailable(this.release)) {
      this.announcedVersion = this.release.version;
      this.save();
    }
  }

  private runScheduledCheck(): Promise<void> {
    if (!this.onAvailable || !this.autoCheck) return Promise.resolve();
    if (this.autoInFlight && this.nextCheckAt !== null) {
      // The time came while a check still runs: look again at the next step, not in a loop.
      if (this.due()) this.nextCheckAt = this.now() + WAKE_CHECK_MS;
      this.scheduleTimer();
      return Promise.resolve();
    }
    this.nextCheckAt = this.now() + DAILY_CHECK_MS;
    this.scheduleTimer();
    return this.checkAutomatically();
  }

  private scheduleTimer(): void {
    this.clearTimer();
    if (!this.onAvailable || !this.autoCheck || this.nextCheckAt === null) return;
    const delay = Math.min(Math.max(0, this.nextCheckAt - this.now()), WAKE_CHECK_MS);
    this.timer = setTimeout(() => {
      this.timer = null;
      if (!this.onAvailable || !this.autoCheck || this.nextCheckAt === null) return;
      if (this.due()) {
        void this.runScheduledCheck();
      } else {
        this.announce();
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

  private async checkAutomatically(): Promise<void> {
    if (!this.autoCheck || this.autoInFlight || !this.canAutoCheckPhase()) return;
    const request = invoke<Release | null>("check_update");
    this.autoInFlight = request;
    try {
      const release = await request;
      this.retryOnOnline = false;
      if (!this.canAutoCheckPhase()) return;
      if (!release) {
        if (this.phase === "available") {
          this.release = null;
          this.phase = "idle";
        }
        return;
      }
      this.release = release;
      this.phase = "available";
      this.announce();
    } catch {
      if (this.onAvailable && this.autoCheck && this.canAutoCheckPhase()) {
        this.retryOnOnline = true;
        this.nextCheckAt = this.now() + WAKE_CHECK_MS;
        this.scheduleTimer();
      }
    } finally {
      if (this.autoInFlight === request) this.autoInFlight = null;
    }
  }

  async check() {
    if (!["idle", "current", "available", "error"].includes(this.phase)) return;
    this.phase = "checking";
    try {
      const release = await (this.autoInFlight ?? invoke<Release | null>("check_update"));
      this.retryOnOnline = false;
      this.release = release;
      this.phase = release ? "available" : "current";
      if (release && release.version !== this.announcedVersion) {
        this.announcedVersion = release.version;
        this.save();
      }
    } catch {
      this.retryOnOnline = true;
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
