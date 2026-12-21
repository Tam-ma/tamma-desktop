import { tick } from "svelte";
import { daemon } from "../stores/daemon.svelte";
import { ui } from "../stores/ui.svelte";

/** `cancel`: the person closed the quit prompt without quitting. */
export async function requestQuit(choice?: "quit" | "background" | "cancel"): Promise<void> {
  ui.flushDrafts();
  try {
    await daemon.request("quit_ui", choice ? { choice } : {});
  } catch (e) {
    ui.notice = { level: "error", message: e instanceof Error ? e.message : String(e) };
  }
}

export function newWorkflow(): void {
  ui.closeView();
  void tick().then(() => document.querySelector<HTMLTextAreaElement>("#workflow-composer")?.focus());
}
