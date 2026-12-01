import { daemon } from "../stores/daemon.svelte";
import type { FocusMainWindowResult } from "../ipc/types";

export function focusMainWindow(): Promise<FocusMainWindowResult> {
  return daemon.request("focus_main_window", {});
}
