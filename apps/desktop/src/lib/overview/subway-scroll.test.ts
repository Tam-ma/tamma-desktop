import { describe, expect, it } from "vitest";
import { subwayScrollTarget } from "./subway-scroll";

describe("subwayScrollTarget", () => {
  it("shows the current station with its branch pills when they fit the view", () => {
    // Station at 616, pills spanning 484…612: centre the whole group (550).
    expect(subwayScrollTarget({ stationX: 616, extents: [[484, 612]], clientWidth: 194, maxScroll: 782 })).toBe(550 - 97);
  });

  it("centres the station alone when its pills don't fit, and stays within the scroll range", () => {
    expect(subwayScrollTarget({ stationX: 616, extents: [[100, 900]], clientWidth: 194, maxScroll: 782 })).toBe(616 - 97);
    expect(subwayScrollTarget({ stationX: 20, extents: [], clientWidth: 194, maxScroll: 782 })).toBe(0);
    expect(subwayScrollTarget({ stationX: 960, extents: [], clientWidth: 194, maxScroll: 782 })).toBe(782);
  });
});
