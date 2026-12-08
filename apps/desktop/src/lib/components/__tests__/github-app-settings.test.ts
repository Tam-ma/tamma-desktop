import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { tammaAi } from "../../brain/brain.svelte";
import { ago, safeInstallUrl } from "../../brain/github-app";
import { normalizeBrainStatus } from "../../brain/tamma-ai";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { daemon } from "../../stores/daemon.svelte";
import GithubAppPanel from "../settings/GithubAppPanel.svelte";

const INSTALL = "https://github.com/apps/tamma-desktop-worker/installations/new?state=s1";

const off = { connected: false, installation_id: null, repos: [], last_event_at_ms: null, updates: "off", problem: null, connect: null };
const connected = (extra: Record<string, unknown> = {}) => ({
  connected: true,
  installation_id: 77,
  connected_at_ms: Date.now() - 3_600_000,
  repos: [
    { project_id: "p-a", project_name: "Website", repo: "acme/site", repo_id: 1, bound: true, problem: null },
    {
      project_id: "p-b",
      project_name: "Docs",
      repo: "acme/docs",
      repo_id: 2,
      bound: false,
      problem: "This repository isn't in the Tamma Desktop app on GitHub, or the GitHub account that connected it can't see it.",
    },
  ],
  last_event_at_ms: Date.now() - 5 * 60_000,
  updates: "live",
  problem: null,
  connect: null,
  ...extra,
});

/** Signed in, Tamma AI on, this computer linked and the notice accepted: GitHub can connect. */
const READY = normalizeBrainStatus({
  tamma_ai_enabled: true,
  workflow_consent: true,
  device_registered: true,
  signed_in: true,
  seat_tier: "pro",
  tamma_ai_entitled: true,
  seat_refreshable: true,
});

beforeEach(() => {
  tammaAi.status = READY;
});

/** Answers ops from a script: each op name maps to a queue of answers (the last repeats). */
function serve(script: Partial<Record<DaemonOp["op"], unknown[]>>) {
  const ops: DaemonOp[] = [];
  const opened: string[] = [];
  vi.spyOn(daemon, "call").mockImplementation(async (op: DaemonOp) => {
    ops.push(op);
    const q = script[op.op];
    if (!q || q.length === 0) throw new Error(`unexpected ${op.op}`);
    return q.length > 1 ? q.shift() : q[0];
  });
  vi.spyOn(daemon, "request").mockImplementation((async (cmd: string, args: { url?: string }) => {
    if (cmd === "open_external") {
      opened.push(args.url ?? "");
      return null;
    }
    throw new Error(`unexpected ${cmd}`);
  }) as typeof daemon.request);
  return { ops, opened };
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  tammaAi.status = null;
});

function expectPlainWords(el: HTMLElement): void {
  const text = el.textContent?.toLowerCase() ?? "";
  for (const banned of ["orchestrator", " orc ", "daemon", "tammad", "brain"]) {
    expect(text).not.toContain(banned);
  }
}

describe("Settings → GitHub updates", () => {
  it("connects through the browser and shows the repositories once GitHub sends the person back", async () => {
    const waiting = { ...off, connect: { connect_id: "ghc-1", status: "waiting", install_url: INSTALL, needs_code: false } };
    const { ops, opened } = serve({
      brain_github_status: [off, waiting, connected({ connect: { connect_id: "ghc-1", status: "connected", needs_code: false } })],
      brain_github_connect_start: [waiting],
    });
    render(GithubAppPanel, { props: { pollMs: 10 } });
    expect(await screen.findByTestId("github-app-not-connected")).toHaveTextContent("Not connected");
    await fireEvent.click(screen.getByTestId("github-app-connect"));
    expect(await screen.findByTestId("github-app-connecting")).toHaveTextContent("Install Tamma Desktop on GitHub in your browser.");
    // GitHub opens in the system browser, once.
    expect(opened).toEqual([INSTALL]);
    expect(await screen.findByTestId("github-app-connected", {}, { timeout: 2000 })).toHaveTextContent("Connected");
    expect(ops.filter((o) => o.op === "brain_github_connect_start")).toHaveLength(1);
    const repos = screen.getAllByTestId("github-app-repo");
    expect(repos).toHaveLength(2);
    expect(repos[0]).toHaveTextContent("acme/site");
    expect(repos[0]).toHaveTextContent("Website");
    expect(repos[0]).toHaveTextContent("Receiving updates");
    expect(repos[1]).toHaveTextContent("Not receiving updates");
    expect(screen.getByTestId("github-app-repo-problem")).toHaveTextContent("isn't in the Tamma Desktop app");
    expect(screen.getByTestId("github-app-updates")).toHaveTextContent("Arriving as they happen");
    expect(screen.getByTestId("github-app-last-event")).toHaveTextContent("5 minutes ago");
    expect(screen.getByTestId("github-app-installation")).toHaveTextContent("77");
    expectPlainWords(screen.getByTestId("github-app-panel"));
  });

  it("takes the code GitHub shows when the result can't come back on its own", async () => {
    const waiting = { ...off, connect: { connect_id: "ghc-2", status: "waiting", install_url: INSTALL, needs_code: true } };
    const { ops } = serve({
      brain_github_status: [off, waiting],
      brain_github_connect_start: [waiting],
      brain_github_connect_code: [connected()],
    });
    render(GithubAppPanel, { props: { pollMs: 5000 } });
    await fireEvent.click(await screen.findByTestId("github-app-connect"));
    const input = await screen.findByTestId("github-app-code");
    expect(screen.getByTestId("github-app-connecting")).toHaveTextContent("Never give this code to anyone.");
    await fireEvent.input(input, { target: { value: " abcde-12345 " } });
    await fireEvent.submit(screen.getByTestId("github-app-code-form"));
    expect(await screen.findByTestId("github-app-connected")).toBeInTheDocument();
    expect(ops).toContainEqual({ op: "brain_github_connect_code", code: "abcde-12345" });
  });

  it("explains a failed or expired attempt in plain words and offers Connect again", async () => {
    serve({
      brain_github_status: [
        { ...off, connect: { connect_id: "ghc-3", status: "expired", needs_code: false, message: "The GitHub page wasn't finished in time. Click Connect to try again." } },
      ],
    });
    render(GithubAppPanel);
    expect(await screen.findByTestId("github-app-connect-result")).toHaveTextContent("wasn't finished in time");
    expect(screen.getByTestId("github-app-connect")).toBeEnabled();
  });

  it("cancels a pending attempt", async () => {
    const waiting = { ...off, connect: { connect_id: "ghc-4", status: "waiting", install_url: INSTALL, needs_code: false } };
    const cancelled = { ...off, connect: { connect_id: "ghc-4", status: "cancelled", needs_code: false, message: "Connecting was cancelled." } };
    const { ops } = serve({ brain_github_status: [waiting], brain_github_connect_cancel: [cancelled] });
    render(GithubAppPanel, { props: { pollMs: 5000 } });
    await fireEvent.click(await screen.findByTestId("github-app-cancel"));
    expect(await screen.findByTestId("github-app-connect-result")).toHaveTextContent("Connecting was cancelled.");
    expect(ops.some((o) => o.op === "brain_github_connect_cancel")).toBe(true);
  });

  it("never opens a link that isn't GitHub's install page", async () => {
    const evil = { ...off, connect: { connect_id: "ghc-5", status: "waiting", install_url: "https://evil.example/apps/x", needs_code: false } };
    const { opened } = serve({ brain_github_status: [off, evil], brain_github_connect_start: [evil] });
    render(GithubAppPanel, { props: { pollMs: 5000 } });
    await fireEvent.click(await screen.findByTestId("github-app-connect"));
    await screen.findByTestId("github-app-connecting");
    expect(opened).toEqual([]);
    expect(screen.queryByTestId("github-app-open")).toBeNull();
  });

  it("shows problems, checks again, and disconnects only after confirming", async () => {
    const { ops } = serve({
      brain_github_status: [connected({ updates: "paused", problem: "Tamma AI couldn't confirm your sign-in. Sign in again in Settings → Tamma AI." })],
      brain_github_sync: [connected()],
      brain_github_disconnect: [{ ...off, unbound: 1 }],
    });
    render(GithubAppPanel);
    expect(await screen.findByTestId("github-app-problem")).toHaveTextContent("Sign in again");
    expect(screen.getByTestId("github-app-updates")).toHaveTextContent("Paused");
    await fireEvent.click(screen.getByTestId("github-app-sync"));
    await vi.waitFor(() => expect(ops.some((o) => o.op === "brain_github_sync")).toBe(true));
    await fireEvent.click(screen.getByTestId("github-app-disconnect"));
    const confirm = screen.getByTestId("github-app-disconnect-confirm");
    expect(confirm).toHaveTextContent("Stop GitHub updates on this computer?");
    expect(confirm).toHaveTextContent("uninstall Tamma Desktop in your GitHub settings");
    expect(ops.some((o) => o.op === "brain_github_disconnect")).toBe(false);
    await fireEvent.click(screen.getByTestId("github-app-disconnect-yes"));
    expect(await screen.findByTestId("github-app-not-connected")).toBeInTheDocument();
    expect(ops.some((o) => o.op === "brain_github_disconnect")).toBe(true);
    expect(screen.queryByTestId("github-app-repos")).toBeNull();
  });

  it("offers no Disconnect while using another computer's sign-in", async () => {
    tammaAi.status = { ...READY, borrowedSeat: true };
    serve({ brain_github_status: [connected()] });
    render(GithubAppPanel);
    expect(await screen.findByTestId("github-app-sync")).toBeInTheDocument();
    expect(screen.queryByTestId("github-app-disconnect")).toBeNull();
  });

  it("says when no project uses GitHub and when the status can't be read", async () => {
    serve({ brain_github_status: [connected({ repos: [], last_event_at_ms: null })] });
    render(GithubAppPanel);
    expect(await screen.findByTestId("github-app-no-repos")).toHaveTextContent("None of your projects use a GitHub repository yet.");
    expect(screen.getByTestId("github-app-last-event")).toHaveTextContent("None yet");
    cleanup();
    vi.restoreAllMocks();
    serve({});
    render(GithubAppPanel);
    expect(await screen.findByTestId("github-app-error")).toHaveTextContent("Couldn't check GitHub updates.");
  });

  it("says why a typed code was refused while the attempt keeps waiting", async () => {
    const waiting = { ...off, connect: { connect_id: "ghc-6", status: "waiting", install_url: INSTALL, needs_code: true } };
    const refused = {
      ...off,
      connect: { ...waiting.connect, message: "That code doesn't look right. It has ten letters and numbers, like ABCDE-12345." },
    };
    serve({ brain_github_status: [waiting], brain_github_connect_code: [refused] });
    render(GithubAppPanel, { props: { pollMs: 5000 } });
    await fireEvent.input(await screen.findByTestId("github-app-code"), { target: { value: "ABCDE-FGHJU" } });
    await fireEvent.submit(screen.getByTestId("github-app-code-form"));
    expect(await screen.findByTestId("github-app-connect-note")).toHaveTextContent("doesn't look right");
    expect(screen.getByTestId("github-app-code-form")).toBeInTheDocument();
  });

  it("looks again shortly after Check again, and after a Tamma AI sign-in change", async () => {
    const { ops } = serve({ brain_github_status: [connected()], brain_github_sync: [connected()] });
    render(GithubAppPanel, { props: { recheckMs: 10 } });
    await fireEvent.click(await screen.findByTestId("github-app-sync"));
    await vi.waitFor(() => expect(ops.filter((o) => o.op === "brain_github_status").length).toBeGreaterThanOrEqual(3));
    const before = ops.filter((o) => o.op === "brain_github_status").length;
    tammaAi.status = { ...(tammaAi.status ?? ({} as NonNullable<typeof tammaAi.status>)), signedIn: false, enabled: true, email: null };
    await vi.waitFor(() => expect(ops.filter((o) => o.op === "brain_github_status").length).toBeGreaterThan(before));
  });

  it("describes times plainly", () => {
    const now = 1_000_000_000;
    expect(ago(now - 10_000, now)).toBe("just now");
    expect(ago(now - 60_000, now)).toBe("1 minute ago");
    expect(ago(now - 3 * 3_600_000, now)).toBe("3 hours ago");
    expect(ago(now - 2 * 86_400_000, now)).toBe("2 days ago");
  });

  it("opens only GitHub's install page", () => {
    expect(safeInstallUrl(INSTALL)).toBe(INSTALL);
    for (const bad of [
      "https://github.com/apps/x",
      "https://github.com/apps/../login/installations/new",
      "https://github.com/apps/x/installations/new#frag",
      "https://github.com.evil.example/apps/x/installations/new",
      "https://github.com/apps/x/installations/new/extra",
      "https://user@github.com/apps/x/installations/new",
    ]) {
      expect(safeInstallUrl(bad)).toBeNull();
    }
  });
});
