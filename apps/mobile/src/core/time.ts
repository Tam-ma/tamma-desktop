/** Deterministic time formatting (no locale/timezone surprises in tests). */

export const MINUTE_MS = 60_000;
export const HOUR_MS = 60 * MINUTE_MS;
export const DAY_MS = 24 * HOUR_MS;

const WEEKDAYS = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"] as const;

function shifted(ms: number, tzOffsetMinutes: number): Date {
  return new Date(ms + tzOffsetMinutes * MINUTE_MS);
}

/** "14:02" in the given UTC offset. */
export function formatClock(ms: number, tzOffsetMinutes = 0): string {
  const d = shifted(ms, tzOffsetMinutes);
  return `${String(d.getUTCHours()).padStart(2, "0")}:${String(d.getUTCMinutes()).padStart(2, "0")}`;
}

/** "Tue 04:00". */
export function formatWeekdayClock(ms: number, tzOffsetMinutes = 0): string {
  const d = shifted(ms, tzOffsetMinutes);
  return `${WEEKDAYS[d.getUTCDay()] ?? ""} ${formatClock(ms, tzOffsetMinutes)}`;
}

/** Honest staleness: "just now", "3m ago", "2h ago", "4d ago". */
export function formatAge(fromMs: number, nowMs: number): string {
  const delta = Math.max(0, nowMs - fromMs);
  if (delta < MINUTE_MS) return "just now";
  if (delta < HOUR_MS) return `${Math.floor(delta / MINUTE_MS)}m ago`;
  if (delta < DAY_MS) return `${Math.floor(delta / HOUR_MS)}h ago`;
  return `${Math.floor(delta / DAY_MS)}d ago`;
}

/** Minutes since local midnight. */
export function minuteOfDay(ms: number, tzOffsetMinutes = 0): number {
  const d = shifted(ms, tzOffsetMinutes);
  return d.getUTCHours() * 60 + d.getUTCMinutes();
}
