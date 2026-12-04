// @vitest-environment node
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import { ALL_CLI_DRIVERS, installDocsFor } from "../components/settings/providers/providerDriverMeta";
import {
  ALL_SYSTEM_TOOL_INSTALLS,
  CORE_SYSTEM_TOOL_IDS,
  SYSTEM_TOOL_INSTALLS,
  canonicalSystemToolId,
  missingToolFromError,
  missingToolFromMessage,
  resolveToolOs,
  systemToolDocsUrl,
  systemToolInstallFor,
  type ToolOs,
} from "./install-links";

const OSES: readonly ToolOs[] = ["macos", "windows", "linux"];
const EXTERNAL_RS = fileURLToPath(new URL("../../../src-tauri/src/external.rs", import.meta.url));

describe("compiled-in non-provider tool install table", () => {
  it("uses only official vendor HTTPS URLs with no ports or credentials", () => {
    for (const spec of ALL_SYSTEM_TOOL_INSTALLS) {
      expect(spec.vendorHosts.length, spec.id).toBeGreaterThan(0);
      for (const os of OSES) {
        const entry = spec.byOs[os];
        const parsed = new URL(entry.docsUrl);
        expect(parsed.protocol, `${spec.id}/${os}`).toBe("https:");
        expect(parsed.username, `${spec.id}/${os}`).toBe("");
        expect(parsed.password, `${spec.id}/${os}`).toBe("");
        expect(parsed.port, `${spec.id}/${os}`).toBe("");
        expect(spec.vendorHosts, `${spec.id}/${os} host ${parsed.hostname}`).toContain(parsed.hostname);
      }
    }
  });

  it("keeps every compiled-in tool and provider install host in external.rs allowlist", () => {
    const externalSource = readFileSync(EXTERNAL_RS, "utf8");
    const urls = [
      ...ALL_SYSTEM_TOOL_INSTALLS.flatMap((spec) => OSES.map((os) => spec.byOs[os].docsUrl)),
      ...ALL_CLI_DRIVERS.map((driver) => installDocsFor(driver.driverKind)).filter(
        (u): u is string => u !== null,
      ),
    ];
    for (const raw of urls) {
      const { hostname } = new URL(raw);
      expect(externalSource, `external.rs must allow ${hostname}`).toContain(`"${hostname}"`);
    }
  });

  it("provides the exact expected per-OS commands for git, node, npm, and gh", () => {
    expect(CORE_SYSTEM_TOOL_IDS).toEqual(["git", "node", "npm", "gh"]);

    const macGit = SYSTEM_TOOL_INSTALLS.git.byOs.macos.commands.map((c) => c.command);
    expect(macGit).toContain("xcode-select --install");
    expect(macGit).toContain("brew install git");

    const winGit = SYSTEM_TOOL_INSTALLS.git.byOs.windows.commands.map((c) => c.command);
    expect(winGit).toContain("winget install --id Git.Git -e");

    // macOS Cargo uses Homebrew's `rust` formula (on PATH) instead of keg-only `rustup`;
    // Yarn and Linux pnpm do not assume Corepack (omitted in Node 25+).
    expect(SYSTEM_TOOL_INSTALLS.cargo.byOs.macos.commands.map((c) => c.command)).toContain("brew install rust");
    expect(SYSTEM_TOOL_INSTALLS.pnpm.byOs.linux.commands.map((c) => c.command)).toContain("npm install -g pnpm");
    expect(SYSTEM_TOOL_INSTALLS.yarn.byOs.macos.commands.map((c) => c.command)).toContain("brew install yarn");
    expect(SYSTEM_TOOL_INSTALLS.yarn.byOs.windows.commands.map((c) => c.command)).toContain("npm install -g yarn");
    expect(SYSTEM_TOOL_INSTALLS.yarn.byOs.linux.commands.map((c) => c.command)).toContain("npm install -g yarn");

    // Every Linux command in the table is text-only (never auto-run or launched).
    for (const spec of ALL_SYSTEM_TOOL_INSTALLS) {
      for (const cmd of spec.byOs.linux.commands) {
        expect(cmd.textOnly, `${spec.id} linux ${cmd.command}`).toBe(true);
      }
      // Never include piped shell downloaders in any OS command.
      for (const os of OSES) {
        for (const cmd of spec.byOs[os].commands) {
          expect(cmd.command, `${spec.id}/${os}`).not.toMatch(/curl|wget|\|\s*(ba)?sh|\biex\b|Invoke-Expression/i);
        }
      }
    }
  });

  it("never fetches install data from the network", () => {
    const fetchSpy = vi.fn(() => {
      throw new Error("network must never be called");
    });
    vi.stubGlobal("fetch", fetchSpy);
    try {
      for (const spec of ALL_SYSTEM_TOOL_INSTALLS) {
        for (const os of OSES) {
          expect(systemToolDocsUrl(spec.id, os)).toBe(spec.byOs[os].docsUrl);
          expect(systemToolInstallFor(spec.binaryName, os)?.spec.id).toBe(spec.id);
        }
      }
      expect(fetchSpy).not.toHaveBeenCalled();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("resolves OS names, executable aliases, and structured missing-tool errors", () => {
    expect(resolveToolOs("macos", "")).toBe("macos");
    expect(resolveToolOs("windows", "")).toBe("windows");
    expect(resolveToolOs("linux", "")).toBe("linux");
    expect(resolveToolOs(null, "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)")).toBe("macos");
    expect(resolveToolOs(null, "Mozilla/5.0 (Windows NT 10.0; Win64; x64)")).toBe("windows");
    expect(resolveToolOs(null, "Mozilla/5.0 (X11; Linux x86_64)")).toBe("linux");

    expect(canonicalSystemToolId("git.exe")).toBe("git");
    expect(canonicalSystemToolId("/usr/local/bin/node")).toBe("node");
    expect(canonicalSystemToolId("npm.cmd")).toBe("npm");
    expect(canonicalSystemToolId("npx")).toBe("npm");
    expect(canonicalSystemToolId("gh.exe")).toBe("gh");
    expect(canonicalSystemToolId("python3")).toBe("python");
    expect(canonicalSystemToolId("uvx")).toBe("uv");
    expect(canonicalSystemToolId("unknown-tool")).toBeNull();

    expect(missingToolFromError({ code: "GIT.NOT_FOUND", message: "missing" })).toBe("git");
    expect(missingToolFromError({ code: "PROJECT.GIT_UNREADABLE", message: "unreadable" })).toBe("git");
    expect(missingToolFromError({ code: "CONNECTOR.GH_CLI_UNAVAILABLE", message: "missing" })).toBe("gh");
    expect(missingToolFromError(new Error("Git workspaces are unavailable: system git was not found at daemon start"))).toBe("git");
    expect(missingToolFromMessage("`node` was not found on the system path")).toBe("node");
    expect(missingToolFromMessage("`npm.cmd` was not found on the system path")).toBe("npm");
    expect(missingToolFromMessage("`cargo` was not found on the system path")).toBe("cargo");
    expect(missingToolFromMessage("ordinary failure")).toBeNull();
  });

  it("ignores prototype keys in alias and error-message lookups without crashing", () => {
    for (const key of ["constructor", "toString", "valueOf", "__proto__", "hasOwnProperty"]) {
      expect(canonicalSystemToolId(key), key).toBeNull();
      expect(systemToolInstallFor(key, "macos"), key).toBeNull();
      expect(missingToolFromMessage(`\`${key}\` was not found on the system path`), key).toBeNull();
      expect(missingToolFromError(new Error(`\`${key}\` was not found`)), key).toBeNull();
    }
  });
});
