import { expect, it } from "vitest";
import { heldExpiresIn, normalizeOutput, ScrollbackRing } from "./session";

it.each([
  ["UTF-8 two-byte characters", "界é", 2, "é"],
  ["UTF-8 three-byte characters", "a界", 3, "界"],
  ["UTF-8 four-byte characters", "ab🌙", 4, "🌙"],
  ["unpaired surrogate", "abc\udc00", 3, "\udc00"],
  ["partial character larger than the budget", "界", 2, ""],
  ["zero byte capacity", "text", 0, ""],
] as const)("retains the complete suffix for %s", (_case, input, budget, output) => {
  const ring = new ScrollbackRing(20, budget);
  ring.append(input);
  expect(ring.view().map(line => line.text).join("")).toBe(output);
  expect(ring.byteSize).toBe(new TextEncoder().encode(output).length);
});

it.each([
  ["CSI with repeated intermediate bytes", "\x1b[3 +m", ""],
  ["incomplete CSI parameter followed by a newline", "\x1b[3\n", "\n"],
  ["incomplete CSI intermediate followed by a newline", "\x1b[+\n", "\n"],
  ["high byte after an intermediate", "\x1b[+界", "界"],
  ["high byte after a parameter", "\x1b[3界", "界"],
  ["single-character ESC commands", "\x1b@\x1bZ\x1b\\\x1b^\x1b_", ""],
  ["unrecognised ESC suffix", "\x1bz", "z"],
  ["OSC ended by BEL", "\x1b]title\x07", ""],
  ["OSC ended by ST", "\x1b]title\x1b\\", ""],
  ["OSC interrupted by CSI", "\x1b]title\x1b[31m", ""],
  ["stripped controls", "\x00\x0b\x0c\x0e\x7f", ""],
])("renders %s consistently at every transport split", (_case, control, retained) => {
  const frame = "start" + control + "end";
  for (let split = 0; split <= frame.length; split++) {
    const ring = new ScrollbackRing();
    ring.append(frame.slice(0, split));
    ring.append(frame.slice(split));
    expect(ring.view().map(line => line.text).join("\n"), "split at " + split).toBe("start" + retained + "end");
  }
});

it("shows a progress frame while awaiting replacement, and permits an empty overwritten line", () => {
  const ring = new ScrollbackRing();
  ring.append("10%\r");
  expect(ring.view()).toEqual([{ id: -1, text: "10%" }]);
  ring.append("20%\r30%");
  expect(ring.view()).toEqual([{ id: -1, text: "30%" }]);
  ring.clear();
  ring.append("\r\r");
  expect(ring.view()).toEqual([]);
  ring.append("\n");
  expect(ring.view()).toEqual([{ id: 1, text: "" }]);
});

it("distinguishes reset objects from scalar metadata and extracts retry time from plain host errors", () => {
  for (const [reset, expected] of [[{}, true], [false, false], [null, false]] as const) {
    expect(normalizeOutput({ reset, data: "page" }, s => s)).toMatchObject({ reset: expected, data: "page" });
  }
  expect(heldExpiresIn("held, expires in 120 ms")).toBe(120);
  expect(heldExpiresIn(new Error("disconnected"))).toBeNull();
});
