import { openExternal } from "../shell/open-external";
import { Channel, invoke } from "@tauri-apps/api/core";

interface Release {
  version: string;
  notes: string | null;
  manual: boolean;
}
type Phase = "idle" | "checking" | "current" | "available" | "downloading" | "ready" | "confirm" | "installing" | "error";

export class Updates {
  phase = $state<Phase>("idle");
  release = $state<Release | null>(null);
  percent = $state<number | null>(null);
  working = $state(0);
  failed = $state<"check" | "download" | "install" | "link">("check");

  async check() {
    if (!["idle", "current", "available", "error"].includes(this.phase)) return;
    this.phase = "checking";
    try {
      this.release = await invoke<Release | null>("check_update");
      this.phase = this.release ? "available" : "current";
    } catch {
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
