/** AC11 (counters surfaced to the daemon) + AC12 (privacy statement, deploy template hygiene). */
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

import { PRIVACY_STATEMENT } from "@tamma/saqr-protocol/privacy";
import { handleRequest } from "@tamma/saqr-relay/worker";
import { RelayHarness } from "./harness/runtime.js";
import { connectDevice, deviceFrame, registerDevice, startHost } from "./harness/scenario.js";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");
// Mirrors the CI no-secret/no-instance grep. Assembled from fragments so this
// file does not itself contain the literal markers that grep rejects.
const FORBIDDEN_MARKERS = new RegExp(
  [
    ["", "Users", "[A-Za-z0-9._-]+", ""].join("/"),
    ["C:", "Users", ""].join("\\\\"),
    "sk" + "-ant-",
    "sk" + "-proj-",
    "gh" + "p_[A-Za-z0-9]{20,}",
    "lin" + "_api_",
  ].join("|"),
);

describe("AC11 counters-only diagnostics", () => {
  it("surfaces frame, byte, queue-depth and wake counters to the host over diag.query", async () => {
    const h = new RelayHarness();
    const s = await startHost(h);
    await registerDevice(s, "phone-001");
    await s.host.sendControl({ t: "wake.register", endpointRef: "fcm:diag-ref", wakeCode: "wk_diag_000001" });
    const phone = await connectDevice(s, "phone-001");
    await phone.send(deviceFrame(s, "phone-001", { holdable: false, frameType: "event", padding: 100 }).frame);
    await s.host.close();
    await phone.send(deviceFrame(s, "phone-001").frame);
    await phone.send(deviceFrame(s, "phone-001").frame);
    const host = await (await import("./harness/scenario.js")).reconnectHost(s);
    await host.sendControl({ t: "diag.query" });
    const diag = host.lastControl("diag");

    expect(diag.counters).toMatchObject({
      frames_in: 3,
      frames_held: 2,
      frames_forwarded: 1,
      frames_redelivered: 2,
      wake_sent: 1,
      wake_suppressed: 1,
    });
    expect(diag.counters.bytes_in).toBeGreaterThan(0);
    expect(diag.counters.bytes_out).toBeGreaterThan(0);
    expect(diag.gauges).toMatchObject({ queue_depth: 2, host_online: 1, device_sockets: 1, allowlist_devices: 1 });
    expect(diag.gauges.held_bytes).toBeGreaterThan(0);
    // Only numbers: no ids, no content.
    for (const value of [...Object.values(diag.counters), ...Object.values(diag.gauges)]) expect(typeof value).toBe("number");
    expect(Object.keys(diag.counters).join(",")).not.toMatch(/phone|cmd-/);
  });
});

describe("AC12 deployment and privacy statement", () => {
  it("serves the versioned privacy statement at /v1/privacy", async () => {
    const h = new RelayHarness();
    const response = await handleRequest(new Request(`${h.origin}/v1/privacy`), h.env, { now: h.now });
    expect(response.status).toBe(200);
    const body = (await response.json()) as typeof PRIVACY_STATEMENT;
    expect(body.version).toMatch(/^\d+\.\d+\.\d+$/);
    expect(body.summary).toMatch(/timing, sizes and counts/);
    expect(body.canSee.length).toBeGreaterThan(0);
    expect(body.limits.length).toBeGreaterThan(0); // never overstates: limits are part of the statement
  });

  it("PRIVACY.md is in sync with the exported statement", () => {
    const doc = readFileSync(join(ROOT, "PRIVACY.md"), "utf8");
    expect(doc).toContain(`Version: ${PRIVACY_STATEMENT.version}`);
    expect(doc).toContain(`Effective: ${PRIVACY_STATEMENT.effective}`);
    expect(doc).toContain(PRIVACY_STATEMENT.summary);
    for (const line of [
      ...PRIVACY_STATEMENT.canSee,
      ...PRIVACY_STATEMENT.cannotSee,
      ...PRIVACY_STATEMENT.retention,
      ...PRIVACY_STATEMENT.limits,
    ]) {
      expect(doc).toContain(`- ${line}`);
    }
  });

  it("the statement does not overclaim (no 'anonymous', 'nothing', 'zero metadata' style promises)", () => {
    const text = JSON.stringify(PRIVACY_STATEMENT).toLowerCase();
    for (const overclaim of ["anonymous", "sees nothing", "zero metadata", "no metadata", "untraceable", "military"]) {
      expect(text).not.toContain(overclaim);
    }
  });

  it("wrangler.toml is a clean template: SQLite DO migration, no account ids, routes or secrets", () => {
    const toml = readFileSync(join(ROOT, "wrangler.toml"), "utf8");
    expect(toml).toMatch(/new_sqlite_classes = \["HostRelayDO"\]/);
    expect(toml).toMatch(/class_name = "HostRelayDO"/);
    expect(toml).toMatch(/main = "src\/worker.ts"/);
    const active = toml.split("\n").filter((l) => !l.trim().startsWith("#")).join("\n");
    expect(active).not.toMatch(/account_id|zone_id|routes\s*=|\btoken\b|[0-9a-f]{32}/i);
  });

  it("wrangler.toml keeps Cloudflare per-request invocation logs off (they would record client IPs)", () => {
    const toml = readFileSync(join(ROOT, "wrangler.toml"), "utf8");
    const active = toml.split("\n").filter((l) => !l.trim().startsWith("#")).join("\n");
    expect(active).toMatch(/\[observability\.logs\]\s*\n\s*invocation_logs\s*=\s*false/);
    expect(active).not.toMatch(/invocation_logs\s*=\s*true/);
    expect(active).not.toMatch(/logpush|tail_consumers/);
  });

  it("no personal machine paths or secret-looking tokens in the relay app", () => {
    const files = [
      "wrangler.toml",
      "PRIVACY.md",
      "README.md",
      "ops/DEPLOY.md",
      "ops/relay-deploy.workflow.yml.example",
      "package.json",
    ];
    for (const file of files) {
      const text = readFileSync(join(ROOT, file), "utf8");
      expect(text, file).not.toMatch(FORBIDDEN_MARKERS);
    }
  });
});
