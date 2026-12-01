import { join } from "node:path";
import { describe, expect, it } from "vitest";
import {
  ACTION_GROUPS,
  AUTONOMY_DIAL,
  ActionCatalog,
  AutonomyDialValue,
  AutonomyPolicy,
  MinAutonomy,
  parseActionKey,
  resolveThreshold,
} from "../src/index.js";
import { FIXTURES_DIR, readJson } from "./helpers.js";

const catalog = ActionCatalog.parse(readJson<{ input: unknown }>(join(FIXTURES_DIR, "action-catalog/valid/sixteen-groups.json")).input);
const basePolicy = AutonomyPolicy.parse(readJson<{ input: unknown }>(join(FIXTURES_DIR, "autonomy-policy/valid/balanced-default.json")).input);
const policy = (patch: Partial<AutonomyPolicy>): AutonomyPolicy => ({ ...basePolicy, ...patch });

describe("Autonomy Dial constants", () => {
  it("pins range 0-100, default 75 and AlwaysHuman = max + 1", () => {
    expect(AUTONOMY_DIAL).toEqual({ min: 0, max: 100, default: 75, alwaysHuman: 101 });
    expect(AutonomyDialValue.safeParse(0).success).toBe(true);
    expect(AutonomyDialValue.safeParse(-1).success).toBe(false);
    expect(AutonomyDialValue.safeParse(AUTONOMY_DIAL.default).success).toBe(true);
    expect(AutonomyDialValue.safeParse(AUTONOMY_DIAL.alwaysHuman).success).toBe(false);
    expect(MinAutonomy.safeParse(0).success).toBe(true);
    expect(MinAutonomy.safeParse(AUTONOMY_DIAL.alwaysHuman).success).toBe(true);
  });

  it("pins exactly 16 groups", () => {
    expect(ACTION_GROUPS).toHaveLength(16);
  });

  it("splits composite keys on the first ':'", () => {
    expect(parseActionKey("tool:git_operations.read")).toEqual({ namespace: "tool", key: "git_operations.read" });
    expect(parseActionKey("effect:mcp.tool.invoke")).toEqual({ namespace: "effect", key: "mcp.tool.invoke" });
    expect(parseActionKey("nope:thing")).toBeUndefined();
  });
});

describe("resolveThreshold (monotone, floor-composed)", () => {
  it("uses the shipped default when no override exists", () => {
    const r = resolveThreshold(catalog, policy({ actionAssignments: [], groupAssignments: [] }), "tool:file_write");
    expect(r).toMatchObject({ minAutonomy: 75, source: "shipped", automated: true });
  });

  it("action override beats group override beats shipped", () => {
    const p = policy({
      groupAssignments: [{ group: "command-execution", minAutonomy: 95 }],
      actionAssignments: [{ actionKey: "tool:shell_execute", minAutonomy: 72 }],
    });
    expect(resolveThreshold(catalog, p, "tool:shell_execute")).toMatchObject({ minAutonomy: 72, source: "action-override", automated: true });
    const groupOnly = policy({ groupAssignments: [{ group: "command-execution", minAutonomy: 95 }], actionAssignments: [] });
    expect(resolveThreshold(catalog, groupOnly, "tool:shell_execute")).toMatchObject({ minAutonomy: 95, source: "group-override", automated: false });
  });

  it("automated iff dial >= threshold, at every boundary", () => {
    for (let dial = AUTONOMY_DIAL.min; dial <= AUTONOMY_DIAL.max; dial++) {
      const r = resolveThreshold(catalog, policy({ globalDial: dial, actionAssignments: [], groupAssignments: [] }), "tool:shell_execute");
      expect(r.automated, `dial ${dial}`).toBe(dial >= 85);
    }
  });

  it("at dial 0 nothing in the shipped catalog is automated", () => {
    const p = policy({ globalDial: 0, actionAssignments: [], groupAssignments: [] });
    for (const d of catalog.descriptors) {
      expect(resolveThreshold(catalog, p, d.key).automated, d.key).toBe(false);
    }
  });

  it("always-escalate floors survive dial 100 and lowering overrides", () => {
    const p = policy({
      globalDial: 100,
      actionAssignments: [{ actionKey: "effect:git.push.force", minAutonomy: 70 }],
      groupAssignments: [{ group: "source-control-write", minAutonomy: 70 }],
    });
    expect(resolveThreshold(catalog, p, "effect:git.push.force")).toMatchObject({
      minAutonomy: AUTONOMY_DIAL.alwaysHuman,
      source: "always-escalate-floor",
      automated: false,
    });
  });

  it("an imported always-escalate floor raises an otherwise automated action", () => {
    const p = policy({ globalDial: 100, alwaysEscalate: [{ actionKey: "tool:file_write", source: "imported", reason: "Legacy policy." }] });
    expect(resolveThreshold(catalog, p, "tool:file_write")).toMatchObject({ source: "always-escalate-floor", automated: false });
  });

  it("dynamic MCP stays human-gated at dial 100", () => {
    const r = resolveThreshold(catalog, policy({ globalDial: 100 }), "effect:mcp.tool.invoke");
    expect(r.automated).toBe(false);
  });

  it("disabled groups deny regardless of dial", () => {
    const r = resolveThreshold(catalog, policy({ globalDial: 100, groupAssignments: [{ group: "code-write", enabled: false }] }), "tool:file_write");
    expect(r).toMatchObject({ enabled: false, automated: false });
  });

  it("non-escalatable automation resolving to AlwaysHuman is denied, not escalated", () => {
    const p = policy({ globalDial: 100, alwaysEscalate: [{ actionKey: "automation:projection-rebuild", source: "user", reason: "Freeze rebuilds." }] });
    expect(resolveThreshold(catalog, p, "automation:projection-rebuild")).toMatchObject({ enabled: false, automated: false });
  });

  it("unknown actions fail closed", () => {
    const r = resolveThreshold(catalog, policy({ globalDial: 100 }), "tool:unregistered_tool");
    expect(r).toMatchObject({ minAutonomy: AUTONOMY_DIAL.alwaysHuman, enabled: false, automated: false });
  });
});
