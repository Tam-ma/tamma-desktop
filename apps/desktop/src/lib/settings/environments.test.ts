import { describe, expect, it } from "vitest";
import { addDatabase, parseTargets, toLabels } from "./environments";

describe("environment labels", () => {
  it("reads targets defensively and treats unknown environments as prod", () => {
    const t = parseTargets({
      targets: [
        { kind: "ssh", name: "web-1", labeled: true, environment: "dev", read_only_role: true },
        { kind: "kube", name: "ctx", environment: "production" },
        { kind: "vpn", name: "x", environment: "dev" },
        { kind: "db", name: "  ", environment: "dev" },
      ],
    });
    expect(t.map((x) => [x.kind, x.name, x.environment, x.labeled])).toEqual([
      ["ssh", "web-1", "dev", true],
      ["kube", "ctx", "prod", false],
    ]);
  });

  it("saves only labeled targets, without display-only fields", () => {
    const t = parseTargets({ targets: [
      { kind: "ssh", name: "a", labeled: true, environment: "qa", detail: "x" },
      { kind: "ssh", name: "b", labeled: false, environment: "prod" },
    ] });
    expect(toLabels(t)).toEqual([{ kind: "ssh", name: "a", environment: "qa", read_only_role: false, redacting: false }]);
  });

  it("adds a database once, labeled prod until changed", () => {
    const one = addDatabase([], " db.internal ");
    expect(one).toEqual([{ kind: "db", name: "db.internal", detail: "", labeled: true, environment: "prod", read_only_role: false, redacting: false }]);
    expect(addDatabase(one, "DB.INTERNAL")).toHaveLength(1);
    expect(addDatabase(one, "  ")).toHaveLength(1);
  });
});
