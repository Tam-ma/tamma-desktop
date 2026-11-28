import { readdirSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import {
  CONTRACTS_VERSION,
  IPC_PROTOCOL_VERSION,
  ServerHello,
  ServerProfile,
  defaultServerProfile,
  isContractCompatible,
  negotiate,
} from "../src/index.js";
import { FIXTURES_DIR, readJson } from "./helpers.js";

interface Scenario {
  description: string;
  server: unknown;
  clientHello: unknown;
  expected: { outcome: "accepted" } | { outcome: "rejected"; code: string; missingCapabilities?: string[] };
}

const scenarioDir = join(FIXTURES_DIR, "ipc-negotiation");
const categories = readdirSync(scenarioDir).sort();
const scenarios = categories.flatMap((cat) =>
  readdirSync(join(scenarioDir, cat))
    .sort()
    .map((f) => [`${cat}/${f}`, readJson<Scenario>(join(scenarioDir, cat, f))] as const),
);

describe("IPC negotiation golden scenarios", () => {
  it("includes compatible, incompatible-major and rejected categories", () => {
    expect(categories).toEqual(["compatible", "incompatible-major", "rejected"]);
  });

  it.each(scenarios)("%s", (_file, scenario) => {
    const server = ServerProfile.parse(scenario.server);
    const response = negotiate(scenario.clientHello, server);
    expect(ServerHello.safeParse(response).success).toBe(true);
    if (scenario.expected.outcome === "accepted") {
      expect(response).toEqual(scenario.expected);
    } else {
      expect(response.outcome).toBe("rejected");
      if (response.outcome !== "rejected") return;
      expect(response.error.code).toBe(scenario.expected.code);
      expect(response.error.server).toEqual({ protocol: server.protocol, contracts: server.contracts });
      if (scenario.expected.missingCapabilities) {
        expect(response.error.missingCapabilities).toEqual(scenario.expected.missingCapabilities);
      }
    }
  });

  it("every incompatible-major scenario fails closed with a MAJOR_MISMATCH code", () => {
    const majors = scenarios.filter(([file]) => file.startsWith("incompatible-major/"));
    expect(majors.length).toBeGreaterThanOrEqual(3);
    for (const [, s] of majors) {
      const r = negotiate(s.clientHello, ServerProfile.parse(s.server));
      expect(r.outcome).toBe("rejected");
      if (r.outcome === "rejected") expect(r.error.code).toMatch(/MAJOR_MISMATCH$/);
    }
  });
});

describe("negotiate()", () => {
  const hello = {
    method: "daemon.hello",
    protocol: { name: "tamma-ipc", ...IPC_PROTOCOL_VERSION },
    contracts: { name: "@tamma/document-contracts", major: CONTRACTS_VERSION.major, minor: CONTRACTS_VERSION.minor },
    client: { kind: "desktop", version: "0.1.0", instanceId: "0193a5c2-7d4e-7b1a-9c3f-2e8d4b6a1f10" },
    encodings: ["json"],
    maxFrameBytes: 1048576,
    requiredCapabilities: [],
    optionalCapabilities: ["event.query"],
  };

  it("never throws on hostile input and always returns a schema-valid response", () => {
    const inputs: unknown[] = [null, undefined, 42, "hello", [], {}, { protocol: null }, { protocol: { major: "1" } }, { protocol: { major: 1.5 } }];
    for (const input of inputs) {
      const r = negotiate(input, defaultServerProfile());
      expect(ServerHello.safeParse(r).success).toBe(true);
      expect(r.outcome).toBe("rejected");
    }
  });

  it("checks the protocol major before the contracts major", () => {
    const r = negotiate({ ...hello, protocol: { ...hello.protocol, major: 9 }, contracts: { ...hello.contracts, major: 9 } }, defaultServerProfile());
    expect(r.outcome === "rejected" && r.error.code).toBe("IPC.PROTOCOL.MAJOR_MISMATCH");
  });

  it("grants only capabilities the daemon offers, sorted", () => {
    const r = negotiate(
      { ...hello, optionalCapabilities: ["sync.subscribe", "event.query", "pty.stream"] },
      defaultServerProfile({ capabilities: ["event.query", "sync.subscribe"] }),
    );
    expect(r.outcome === "accepted" && r.capabilities).toEqual(["event.query", "sync.subscribe"]);
  });

  it("isContractCompatible fails closed on any other major", () => {
    expect(isContractCompatible({ major: CONTRACTS_VERSION.major, minor: 99 })).toBe(true);
    expect(isContractCompatible({ major: CONTRACTS_VERSION.major + 1, minor: 0 })).toBe(false);
    expect(isContractCompatible({ major: CONTRACTS_VERSION.major - 1 })).toBe(false);
    expect(isContractCompatible({ major: Number.NaN })).toBe(false);
  });
});
