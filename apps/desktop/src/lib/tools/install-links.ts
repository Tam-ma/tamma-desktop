/**
 * Compiled-in, per-OS official install documentation and vendor package-manager commands
 * for every non-provider tool Tamma checks (`git`, `node`, `npm`, `gh`, and project check
 * tools).
 *
 * Security & privacy rules:
 * - Never fetched from the network, disk, or a project. This table is reviewed code.
 * - Every URL is `https://` on the tool's official vendor domain, and matches the host
 *   allowlist in `apps/desktop/src-tauri/src/external.rs`.
 * - Commands are shown for the person to copy (or as text only on Linux). Tamma never
 *   runs an installer on its own.
 */
import type { MessageKey } from "../i18n/catalog.en";

export type ToolOs = "macos" | "windows" | "linux";

export type SystemToolId =
  | "git"
  | "node"
  | "npm"
  | "gh"
  | "pnpm"
  | "yarn"
  | "bun"
  | "cargo"
  | "python"
  | "uv"
  | "chromium";

export const CORE_SYSTEM_TOOL_IDS: readonly SystemToolId[] = ["git", "node", "npm", "gh"];

export interface InstallCommand {
  /** Vendor's official package-manager command shown to the person. Never auto-run. */
  readonly command: string;
  /** Short label key identifying the package manager or distro. */
  readonly labelKey: MessageKey;
  /** Shown as plain text only (used for Linux distro commands). */
  readonly textOnly?: boolean;
}

export interface OsInstallEntry {
  /** Official vendor HTTPS install page. */
  readonly docsUrl: string;
  /** Official package-manager commands for this OS, if any. Never auto-run. */
  readonly commands: readonly InstallCommand[];
}

export interface SystemToolInstallSpec {
  readonly id: SystemToolId;
  /** Tool name shown to people. */
  readonly label: string;
  /** Primary command-line binary name. */
  readonly binaryName: string;
  /** Official vendor hostnames permitted for `docsUrl` (verified in tests). */
  readonly vendorHosts: readonly string[];
  /** Per-OS official docs URL and package-manager commands. */
  readonly byOs: Readonly<Record<ToolOs, OsInstallEntry>>;
}

export const SYSTEM_TOOL_INSTALLS: Readonly<Record<SystemToolId, SystemToolInstallSpec>> = {
  git: {
    id: "git",
    label: "Git",
    binaryName: "git",
    vendorHosts: ["git-scm.com"],
    byOs: {
      macos: {
        docsUrl: "https://git-scm.com/downloads/mac",
        commands: [
          { command: "xcode-select --install", labelKey: "tool.install.cmd.xcodeTools" },
          { command: "brew install git", labelKey: "tool.install.cmd.homebrew" },
        ],
      },
      windows: {
        docsUrl: "https://git-scm.com/downloads/win",
        commands: [
          { command: "winget install --id Git.Git -e", labelKey: "tool.install.cmd.winget" },
        ],
      },
      linux: {
        docsUrl: "https://git-scm.com/downloads/linux",
        commands: [
          { command: "sudo apt install git", labelKey: "tool.install.cmd.debianUbuntu", textOnly: true },
          { command: "sudo dnf install git", labelKey: "tool.install.cmd.fedora", textOnly: true },
        ],
      },
    },
  },
  node: {
    id: "node",
    label: "Node.js",
    binaryName: "node",
    vendorHosts: ["nodejs.org"],
    byOs: {
      macos: {
        docsUrl: "https://nodejs.org/en/download",
        commands: [
          { command: "brew install node", labelKey: "tool.install.cmd.homebrew" },
        ],
      },
      windows: {
        docsUrl: "https://nodejs.org/en/download",
        commands: [
          { command: "winget install --id OpenJS.NodeJS.LTS -e", labelKey: "tool.install.cmd.winget" },
        ],
      },
      linux: {
        docsUrl: "https://nodejs.org/en/download",
        commands: [
          { command: "sudo apt install nodejs npm", labelKey: "tool.install.cmd.debianUbuntu", textOnly: true },
          { command: "sudo dnf install nodejs", labelKey: "tool.install.cmd.fedora", textOnly: true },
        ],
      },
    },
  },
  npm: {
    id: "npm",
    label: "npm",
    binaryName: "npm",
    vendorHosts: ["docs.npmjs.com", "nodejs.org"],
    byOs: {
      macos: {
        docsUrl: "https://docs.npmjs.com/downloading-and-installing-node-js-and-npm",
        commands: [
          { command: "brew install node", labelKey: "tool.install.cmd.homebrew" },
        ],
      },
      windows: {
        docsUrl: "https://docs.npmjs.com/downloading-and-installing-node-js-and-npm",
        commands: [
          { command: "winget install --id OpenJS.NodeJS.LTS -e", labelKey: "tool.install.cmd.winget" },
        ],
      },
      linux: {
        docsUrl: "https://docs.npmjs.com/downloading-and-installing-node-js-and-npm",
        commands: [
          { command: "sudo apt install nodejs npm", labelKey: "tool.install.cmd.debianUbuntu", textOnly: true },
          { command: "sudo dnf install nodejs", labelKey: "tool.install.cmd.fedora", textOnly: true },
        ],
      },
    },
  },
  gh: {
    id: "gh",
    label: "GitHub CLI",
    binaryName: "gh",
    vendorHosts: ["cli.github.com", "github.com"],
    byOs: {
      macos: {
        docsUrl: "https://cli.github.com/",
        commands: [
          { command: "brew install gh", labelKey: "tool.install.cmd.homebrew" },
        ],
      },
      windows: {
        docsUrl: "https://cli.github.com/",
        commands: [
          { command: "winget install --id GitHub.cli -e", labelKey: "tool.install.cmd.winget" },
        ],
      },
      linux: {
        docsUrl: "https://github.com/cli/cli/blob/trunk/docs/install_linux.md",
        commands: [
          { command: "sudo apt install gh", labelKey: "tool.install.cmd.debianUbuntu", textOnly: true },
          { command: "sudo dnf install gh", labelKey: "tool.install.cmd.fedora", textOnly: true },
        ],
      },
    },
  },
  pnpm: {
    id: "pnpm",
    label: "pnpm",
    binaryName: "pnpm",
    vendorHosts: ["pnpm.io"],
    byOs: {
      macos: {
        docsUrl: "https://pnpm.io/installation",
        commands: [
          { command: "brew install pnpm", labelKey: "tool.install.cmd.homebrew" },
        ],
      },
      windows: {
        docsUrl: "https://pnpm.io/installation",
        commands: [
          { command: "winget install --id pnpm.pnpm -e", labelKey: "tool.install.cmd.winget" },
        ],
      },
      linux: {
        docsUrl: "https://pnpm.io/installation",
        commands: [
          { command: "npm install -g pnpm", labelKey: "tool.install.cmd.npm", textOnly: true },
        ],
      },
    },
  },
  yarn: {
    id: "yarn",
    label: "Yarn",
    binaryName: "yarn",
    vendorHosts: ["yarnpkg.com"],
    byOs: {
      macos: {
        docsUrl: "https://yarnpkg.com/getting-started/install",
        commands: [
          { command: "npm install -g corepack && corepack enable", labelKey: "tool.install.cmd.corepack" },
        ],
      },
      windows: {
        docsUrl: "https://yarnpkg.com/getting-started/install",
        commands: [
          { command: "npm install -g corepack && corepack enable", labelKey: "tool.install.cmd.corepack" },
        ],
      },
      linux: {
        docsUrl: "https://yarnpkg.com/getting-started/install",
        commands: [
          {
            command: "npm install -g corepack && corepack enable",
            labelKey: "tool.install.cmd.corepack",
            textOnly: true,
          },
        ],
      },
    },
  },
  bun: {
    id: "bun",
    label: "Bun",
    binaryName: "bun",
    vendorHosts: ["bun.sh"],
    byOs: {
      macos: {
        docsUrl: "https://bun.sh/docs/installation",
        commands: [
          { command: "brew install oven-sh/bun/bun", labelKey: "tool.install.cmd.homebrew" },
        ],
      },
      windows: {
        docsUrl: "https://bun.sh/docs/installation",
        commands: [
          { command: "winget install --id Oven-sh.Bun -e", labelKey: "tool.install.cmd.winget" },
        ],
      },
      linux: {
        docsUrl: "https://bun.sh/docs/installation",
        commands: [],
      },
    },
  },
  cargo: {
    id: "cargo",
    label: "Rust & Cargo",
    binaryName: "cargo",
    vendorHosts: ["www.rust-lang.org"],
    byOs: {
      macos: {
        docsUrl: "https://www.rust-lang.org/tools/install",
        commands: [
          { command: "brew install rust", labelKey: "tool.install.cmd.homebrew" },
        ],
      },
      windows: {
        docsUrl: "https://www.rust-lang.org/tools/install",
        commands: [
          { command: "winget install --id Rustlang.Rustup -e", labelKey: "tool.install.cmd.winget" },
        ],
      },
      linux: {
        docsUrl: "https://www.rust-lang.org/tools/install",
        commands: [
          { command: "sudo apt install cargo", labelKey: "tool.install.cmd.debianUbuntu", textOnly: true },
          { command: "sudo dnf install cargo", labelKey: "tool.install.cmd.fedora", textOnly: true },
        ],
      },
    },
  },
  python: {
    id: "python",
    label: "Python",
    binaryName: "python3",
    vendorHosts: ["www.python.org"],
    byOs: {
      macos: {
        docsUrl: "https://www.python.org/downloads/macos/",
        commands: [
          { command: "brew install python", labelKey: "tool.install.cmd.homebrew" },
        ],
      },
      windows: {
        docsUrl: "https://www.python.org/downloads/windows/",
        commands: [
          { command: "winget install --id Python.Python.3.13 -e", labelKey: "tool.install.cmd.winget" },
        ],
      },
      linux: {
        docsUrl: "https://www.python.org/downloads/source/",
        commands: [
          { command: "sudo apt install python3", labelKey: "tool.install.cmd.debianUbuntu", textOnly: true },
          { command: "sudo dnf install python3", labelKey: "tool.install.cmd.fedora", textOnly: true },
        ],
      },
    },
  },
  uv: {
    id: "uv",
    label: "uv",
    binaryName: "uv",
    vendorHosts: ["docs.astral.sh"],
    byOs: {
      macos: {
        docsUrl: "https://docs.astral.sh/uv/getting-started/installation/",
        commands: [
          { command: "brew install uv", labelKey: "tool.install.cmd.homebrew" },
        ],
      },
      windows: {
        docsUrl: "https://docs.astral.sh/uv/getting-started/installation/",
        commands: [
          { command: "winget install --id astral-sh.uv -e", labelKey: "tool.install.cmd.winget" },
        ],
      },
      linux: {
        docsUrl: "https://docs.astral.sh/uv/getting-started/installation/",
        commands: [],
      },
    },
  },
  chromium: {
    id: "chromium",
    label: "Chromium",
    binaryName: "chromium",
    vendorHosts: ["www.chromium.org"],
    byOs: {
      macos: {
        docsUrl: "https://www.chromium.org/getting-involved/download-chromium/",
        commands: [
          { command: "brew install --cask chromium", labelKey: "tool.install.cmd.homebrew" },
        ],
      },
      windows: {
        docsUrl: "https://www.chromium.org/getting-involved/download-chromium/",
        commands: [],
      },
      linux: {
        docsUrl: "https://www.chromium.org/getting-involved/download-chromium/",
        commands: [
          { command: "sudo apt install chromium", labelKey: "tool.install.cmd.debianUbuntu", textOnly: true },
          { command: "sudo dnf install chromium", labelKey: "tool.install.cmd.fedora", textOnly: true },
        ],
      },
    },
  },
};

export const ALL_SYSTEM_TOOL_INSTALLS: readonly SystemToolInstallSpec[] =
  Object.values(SYSTEM_TOOL_INSTALLS);

const TOOL_ALIASES = new Map<string, SystemToolId>([
  ["git", "git"],
  ["node", "node"],
  ["nodejs", "node"],
  ["npm", "npm"],
  ["npx", "npm"],
  ["gh", "gh"],
  ["pnpm", "pnpm"],
  ["yarn", "yarn"],
  ["bun", "bun"],
  ["cargo", "cargo"],
  ["rustc", "cargo"],
  ["python", "python"],
  ["python3", "python"],
  ["py", "python"],
  ["uv", "uv"],
  ["uvx", "uv"],
  ["chromium", "chromium"],
  ["chrome", "chromium"],
  ["google-chrome", "chromium"],
  ["google-chrome-stable", "chromium"],
  ["chromium-browser", "chromium"],
]);

/** Resolves the current OS from `shell_info.platform` or browser userAgent. */
export function resolveToolOs(
  platform: string | null | undefined,
  userAgent = typeof navigator === "undefined" ? "" : navigator.userAgent,
): ToolOs {
  const raw = (platform ?? "").trim().toLowerCase();
  if (raw === "macos" || raw === "darwin" || raw === "mac") return "macos";
  if (raw === "windows" || raw === "win32" || raw === "win64") return "windows";
  if (raw === "linux") return "linux";
  if (/macintosh|mac os x|darwin/i.test(userAgent)) return "macos";
  if (/windows|win32|win64/i.test(userAgent)) return "windows";
  return "linux";
}

/** Normalizes a command or executable name (e.g. `"npm.cmd"`, `"/usr/bin/git"`) to a known tool id. */
export function canonicalSystemToolId(raw: string | null | undefined): SystemToolId | null {
  if (!raw) return null;
  const base = raw.trim().replace(/^.*[/\\]/, "").replace(/\.(exe|cmd|bat)$/i, "").toLowerCase();
  return TOOL_ALIASES.get(base) ?? null;
}

/** Looks up the reviewed install spec and OS-specific entry for a non-provider tool. */
export function systemToolInstallFor(
  toolOrAlias: string | null | undefined,
  os: ToolOs,
): { spec: SystemToolInstallSpec; entry: OsInstallEntry } | null {
  const id = canonicalSystemToolId(toolOrAlias);
  if (!id) return null;
  const spec = SYSTEM_TOOL_INSTALLS[id];
  const entry = spec.byOs[os];
  if (!entry.docsUrl.startsWith("https://")) return null;
  return { spec, entry };
}

/** Returns only the official HTTPS install docs URL for a non-provider tool on `os`, or `null`. */
export function systemToolDocsUrl(toolOrAlias: string | null | undefined, os: ToolOs): string | null {
  return systemToolInstallFor(toolOrAlias, os)?.entry.docsUrl ?? null;
}

const BACKTICK_NOT_FOUND = /`([^`\s]+)`\s+was not found/i;

/**
 * Identifies a known missing non-provider tool from a structured host error or message
 * (e.g. `GIT.NOT_FOUND`, `PROJECT.GIT_UNREADABLE`, `CONNECTOR.GH_CLI_UNAVAILABLE`,
 * `` `node` was not found on the system path ``, or `system git was not found`).
 */
export function missingToolFromError(error: unknown): SystemToolId | null {
  const code =
    error && typeof error === "object" && "code" in error
      ? String((error as { code?: unknown }).code ?? "")
      : "";
  if (code === "GIT.NOT_FOUND" || code === "PROJECT.GIT_UNREADABLE") return "git";
  if (code === "CONNECTOR.GH_CLI_UNAVAILABLE") return "gh";

  const message =
    typeof error === "string"
      ? error
      : error instanceof Error
        ? error.message
        : error && typeof error === "object" && "message" in error
          ? String((error as { message?: unknown }).message ?? "")
          : "";
  return missingToolFromMessage(message);
}

/** Extracts a known missing tool from a plain error or check-failure reason string. */
export function missingToolFromMessage(message: string | null | undefined): SystemToolId | null {
  if (!message) return null;
  const backtick = BACKTICK_NOT_FOUND.exec(message);
  if (backtick?.[1]) {
    const matched = canonicalSystemToolId(backtick[1]);
    if (matched) return matched;
  }
  if (/\bsystem git\b.*\b(unavailable|not found)\b|\bcouldn't find git\b/i.test(message)) {
    return "git";
  }
  if (/\bGitHub CLI\b.*\bcould not be found\b|\bgh\b.*\bnot found\b/i.test(message)) {
    return "gh";
  }
  return null;
}
