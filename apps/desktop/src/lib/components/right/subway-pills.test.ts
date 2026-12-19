import { cleanup, render, screen } from "@testing-library/svelte";
import { afterEach, describe, expect, it } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import type { OverviewSubwayMap } from "../../overview/model";
import SubwayQueueMap from "./SubwayQueueMap.svelte";

const station = (id: string, branches: OverviewSubwayMap["stations"][number]["branches"] = []) => ({
  id, title: id, status: "in_progress" as const, isCurrent: id === "s2", branches, target: { kind: "none" as const },
});
const branch = (id: string, rejoinIndex: number) => ({
  id, label: "A rather long branch label", role: "developer", status: "in_progress" as const, colorVar: "var(--color-info)", rejoinIndex,
  target: { kind: "none" as const },
});
// Branches off the last station end in the line's padding, at the map's edge.
const MAP: OverviewSubwayMap = { lineTitle: "D15-26", currentIndex: 1, stations: [station("s1"), station("s2", []), station("s3", [branch("b1", 2), branch("b2", 2)])] };

afterEach(() => {
  cleanup();
  i18n.setLocale("en");
  i18n.experimental = [];
});

describe("subway branch pills", () => {
  for (const lang of ["en", "ar"] as const) {
    it(`stay inside the map at its edge (${lang}), and wrap their label rather than clip it`, () => {
      if (lang === "ar") {
        i18n.setExperimental(["arabic"]);
        i18n.setLocale("ar");
      }
      render(SubwayQueueMap, { props: { map: MAP, onSelect: () => {} } });
      const width = Number(screen.getByTestId("subway-queue-map").querySelector("svg")!.getAttribute("width"));
      for (const pill of screen.getAllByTestId("subway-branch")) {
        const left = Number.parseFloat(pill.style.left);
        // Half the pill's widest box (`max-w-[128px]`).
        const half = 64;
        expect(pill.className).toContain("max-w-[128px]");
        expect(left - half).toBeGreaterThanOrEqual(0);
        expect(left + half).toBeLessThanOrEqual(width);
        expect(pill.className).toContain("whitespace-normal");
      }
    });
  }
});
