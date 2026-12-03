/** Words for the background service in About → Details (`ServiceDetails.svelte`). */
import type { ServiceInfo } from "../ipc/types";

/** "3 d 4 h", "2 h 14 min", "5 min", "under a minute". */
export function uptimeText(ms: number): string {
  const min = Math.floor(ms / 60_000);
  if (min < 1) return "under a minute";
  const d = Math.floor(min / 1440);
  const h = Math.floor((min % 1440) / 60);
  const m = min % 60;
  if (d > 0) return h > 0 ? `${d} d ${h} h` : `${d} d`;
  if (h > 0) return m > 0 ? `${h} h ${m} min` : `${h} h`;
  return `${m} min`;
}

/** "running · connected · session live", "not running", … */
export function serviceStateText(i: ServiceInfo): string {
  if (!i.running) return "not running";
  const parts = ["running", i.attached ? "connected" : "not connected"];
  if (i.attached) parts.push(i.sessionLive ? "session live" : "no live session");
  if (i.launchedByApp === false) parts.push("started from the command line");
  return parts.join(" · ");
}
