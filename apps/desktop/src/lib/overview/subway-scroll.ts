/** Room kept on each side when the station and its branch pills are shown together. */
const MARGIN = 8;

/**
 * Where the subway map's own horizontal scroller goes so "You are here" is in view: the current
 * station together with its branch pills (`extents`, each `[left, right]`) when they all fit,
 * else the station alone, centred. Always within `[0, maxScroll]`.
 */
export function subwayScrollTarget(args: {
  stationX: number;
  extents: readonly (readonly [number, number])[];
  clientWidth: number;
  maxScroll: number;
}): number {
  const { stationX, extents, clientWidth, maxScroll } = args;
  let lo = stationX;
  let hi = stationX;
  for (const [l, r] of extents) {
    lo = Math.min(lo, l);
    hi = Math.max(hi, r);
  }
  const centre = hi - lo <= clientWidth - MARGIN * 2 ? (lo + hi) / 2 : stationX;
  return Math.max(0, Math.min(maxScroll, centre - clientWidth / 2));
}
