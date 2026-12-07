import { cleanup, render, screen } from "@testing-library/svelte";
import type { ComponentProps } from "svelte";
import { afterEach, expect, it } from "vitest";
import QrCodeSvg from "../components/settings/devices/QrCodeSvg.svelte";
import { QrCode, QrSegment } from "./qrcodegen";

afterEach(cleanup);

const levels = { L: QrCode.Ecc.LOW, M: QrCode.Ecc.MEDIUM, Q: QrCode.Ecc.QUARTILE, H: QrCode.Ecc.HIGH } satisfies Record<NonNullable<ComponentProps<typeof QrCodeSvg>["level"]>, typeof QrCode.Ecc.LOW>;

it.each(Object.keys(levels) as (keyof typeof levels)[])("paints every encoded module at correction level %s", (level) => {
  const value = "tamma://pair/fixture";
  const margin = 4;
  const qr = QrCode.encodeBinary(Array.from(new TextEncoder().encode(value)), levels[level]);
  render(QrCodeSvg, { props: { value, margin, level, label: "Pair computer" } });
  const svg = screen.getByRole("img", { name: "Pair computer" });
  const width = qr.size + 2 * margin;
  expect(svg).toHaveAttribute("viewBox", `0 0 ${width} ${width}`);
  const path = svg.querySelector("path")!.getAttribute("d")!;
  const painted = new Set<number>();
  for (const run of path.matchAll(/M(\d+) (\d+)h(\d+)v1H(\d+)z/g)) {
    const [x, y, length, end] = run.slice(1).map(Number) as [number, number, number, number];
    expect(end).toBe(x);
    for (let i = 0; i < length; i++) painted.add(y * width + x + i);
  }
  const expected = new Set<number>();
  for (let y = 0; y < qr.size; y++) {
    for (let x = 0; x < qr.size; x++) {
      if (qr.getModule(x, y)) expected.add((y + margin) * width + x + margin);
    }
  }
  expect(painted).toEqual(expected);
});

it("selects the compact encoding and counts character headers across QR versions", () => {
  expect(QrSegment.makeSegments("")).toEqual([]);
  const [digits] = QrSegment.makeSegments("012");
  expect(digits!.mode).toBe(QrSegment.Mode.NUMERIC);
  expect(digits!.getData().join("")).toBe("0000001100");
  expect(QrSegment.getTotalBits([digits!], 1)).toBe(24);
  expect(QrSegment.getTotalBits([digits!], 10)).toBe(26);
  expect(QrSegment.getTotalBits([digits!], 27)).toBe(28);
  expect(QrSegment.makeSegments("A1")[0]!.mode).toBe(QrSegment.Mode.ALPHANUMERIC);
  expect(QrSegment.makeSegments("界")[0]!.numChars).toBe(3);
  expect(() => QrSegment.makeNumeric("3.0")).toThrow();
  expect(() => QrSegment.makeAlphanumeric("a")).toThrow();
  expect(() => QrCode.encodeSegments([QrSegment.makeBytes(Array(64).fill(0))], QrCode.Ecc.HIGH, 1, 1)).toThrow("Data too long");
  expect(() => QrCode.encodeSegments([], QrCode.Ecc.LOW, 0)).toThrow(RangeError);
});

it.each([[0, 8], [127, 8], [128, 16], [16383, 16], [16384, 24], [999999, 24]])(
  "encodes ECI assignment %i in %i bits", (assignment, bits) => {
    const segment = QrSegment.makeEci(assignment!);
    expect(segment.getData()).toHaveLength(bits!);
    expect(QrSegment.getTotalBits([segment], 1)).toBe(bits! + 4);
  },
);

it.each([-1, 1000000])("refuses unrepresentable ECI assignment %i", (assignment) => {
  expect(() => QrSegment.makeEci(assignment)).toThrow(RangeError);
});
