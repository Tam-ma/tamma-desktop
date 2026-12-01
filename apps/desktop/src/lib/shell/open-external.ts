import { daemon } from "../stores/daemon.svelte";

export function openExternal(url: string): Promise<null> {
  return daemon.request("open_external", { url });
}
