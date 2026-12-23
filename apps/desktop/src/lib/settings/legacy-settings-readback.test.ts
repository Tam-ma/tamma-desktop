import { expect, it } from "vitest";
import { normalizeImportStatus, normalizeProvenance, reauthProgress } from "../config/layers";
import { parseNetHosts } from "./net-hosts";
import { humanize, parsePage, stageEntries } from "./prompts";

it("shows the effective setting and skips unrecognized source layers when reading a provenance chain", () => {
  const read = normalizeProvenance({ path: "config.studio.preset", found: true, winning_layer: "global", chain: [
    { layer: "builtin", value: "balanced-75" }, { layer: "future", value: "obsolete" }, { layer: "global", value: "custom" },
  ] });
  expect(read).toEqual({ path: "config.studio.preset", found: true, winning: "global", chain: [
    { layer: "builtin", value: "balanced-75" }, { layer: "global", value: "custom" },
  ] });
});

it("keeps only actionable reauthorization requirements and uses the id as a missing display name", () => {
  const result = normalizeImportStatus({ imports: [{ reauth: [{ integration_kind: "jira" }, { requirement_id: "work-git", integration_kind: "gitlab", status: "completed" }] }] });
  expect(result.reauth).toEqual([{ id: "work-git", name: "work-git", kind: "gitlab", status: "completed" }]);
  expect(reauthProgress(result.reauth)).toEqual({ done: 1, total: 1, complete: true });
});

it("keeps explicit tool settings when a restored prompt library is sorted into workflow stages", () => {
  const row = (role: string, stage: string, enableTools: boolean) => ({ role, action: "write", source: "project", stages: [stage], front_matter: { enableTools } });
  const parsed = parsePage({ prompts: [row("author", "docs", false), row("planner", "plan", true)] });
  expect(stageEntries(parsed.prompts).map(p => [p.role, p.frontMatter.enableTools])).toEqual([["planner", true], ["author", false]]);
  expect(parsePage(null)).toEqual({ prompts: [], commit: "", nextAfter: null });
  expect(parsePage({ commit: "old", prompts: "unavailable" })).toEqual({ prompts: [], commit: "old", nextAfter: null });
  expect(humanize("_")).toBe("_");
});

it("omits incomplete listed hosts from the rows available for a settings change", () => {
  expect(parseNetHosts({ listed: [
    { host: "unidentified.example" }, { entry_id: "empty" }, { host: "docs.example", entry_id: "valid", list: "warn" },
  ] }).listed.map(row => [row.entryId, row.host, row.list])).toEqual([["valid", "docs.example", "warn"]]);
});
