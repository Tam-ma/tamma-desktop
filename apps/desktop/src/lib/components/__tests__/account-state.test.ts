/**
 * Settings → Tamma AI account tells one story: the connection line, "This computer", the
 * GitHub updates button and the sign-in toast all come from `tammaAi.account`. Each state is
 * rendered with both sections, and the toast is produced by a real sign-in poll.
 */
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { deriveAccount, linkErrorKey, linkFailureFor, safeCode, signInToast } from "../../brain/account-state";
import { tammaAi } from "../../brain/brain.svelte";
import { normalizeBrainLogin, normalizeBrainStatus } from "../../brain/tamma-ai";
import { i18n } from "../../i18n/i18n.svelte";
import type { DaemonOp } from "../../ipc/daemon-ops";
import { TransportError } from "../../ipc/transport";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";
import TammaAiPanel from "../prefs/TammaAiPanel.svelte";
import GithubAppPanel from "../settings/GithubAppPanel.svelte";

const NOW = Date.now();
const INSTALL = "https://github.com/apps/tamma-desktop-worker/installations/new?state=s1";
const ghOff = { connected: false, installation_id: null, repos: [], last_event_at_ms: null, updates: "off", problem: null, connect: null };

interface Fake {
  signedIn: boolean;
  enabled: boolean;
  registered: boolean;
  consent: boolean;
  entitled: boolean;
  expiresAtMs: number | null;
  refreshable: boolean;
  /** The engine tammad reports for new runs. */
  engine?: "full" | "lite";
  /** Registered with the full Brain (defaults to `registered`). */
  fullRegistered?: boolean;
  /** When set, `brain_device_register` fails with this code (and a message holding a secret). */
  registerFails: string | null;
  /** tammad runs with `TAMMA_BORROWED_SEAT=1` (another computer's sign-in). */
  borrowed?: boolean;
}

const base: Fake = {
  signedIn: true,
  enabled: false,
  registered: false,
  consent: false,
  entitled: true,
  expiresAtMs: NOW + 3_600_000,
  refreshable: true,
  registerFails: null,
};

function statusOf(f: Fake): Record<string, unknown> {
  return {
    tamma_ai_enabled: f.enabled,
    workflow_consent: f.consent,
    brain_url: "https://brain.tamma.dev",
    device_id: "dev-1",
    key_thumbprint: "thumb-test",
    device_registered: f.registered,
    full_registered: f.fullRegistered ?? f.registered,
    signed_in: f.signedIn,
    email: f.signedIn ? "ada@example.com" : null,
    seat_tier: f.signedIn ? "pro" : "free",
    engine: f.engine ?? "full",
    engine_choice: f.engine ?? "full",
    engine_choosable: f.signedIn,
    tamma_ai_entitled: f.entitled,
    seat_expires_at_ms: f.signedIn ? f.expiresAtMs : null,
    seat_refreshable: f.signedIn && f.refreshable,
    auth_url: "https://desktop.tamma.dev",
    active_login: null,
    active_runs: 0,
    borrowed_seat: f.borrowed ?? false,
  };
}

/** A small tammad: Tamma AI ops plus GitHub status; the login poll answers `login`. */
function serve(f: Fake, login: Record<string, unknown> | null = null) {
  const ops: DaemonOp[] = [];
  vi.spyOn(daemon, "request").mockImplementation((async (cmd: string, args: { op?: DaemonOp }) => {
    if (cmd !== "daemon_call" || !args.op) return null;
    const op = args.op;
    ops.push(op);
    switch (op.op) {
      case "brain_status":
        return statusOf(f);
      case "brain_configure":
        if (op.tamma_ai_enabled !== undefined) f.enabled = op.tamma_ai_enabled;
        if (op.engine !== undefined) {
          f.engine = op.engine;
          // tammad registers for the new engine itself and reports a failure this way.
          if (f.registerFails) return { ...statusOf(f), auto_register_error: f.registerFails };
        }
        return statusOf(f);
      case "brain_workflow_consent":
        f.consent = true;
        return { accepted: true };
      case "brain_device_register":
        if (!f.enabled) throw new TransportError("ENTITLEMENT.TAMMA_AI_REQUIRED", "Tamma AI is off");
        if (f.registerFails) throw new TransportError(f.registerFails, "refused: server detail QX-77 for ada@example.com");
        f.registered = true;
        f.fullRegistered = true;
        return { device_registered: true };
      case "brain_login_status":
        return login;
      case "brain_github_status":
        return ghOff;
      case "brain_github_connect_start":
        return { ...ghOff, connect: { connect_id: "ghc-1", status: "waiting", install_url: INSTALL, needs_code: false } };
      default:
        return null;
    }
  }) as typeof daemon.request);
  return ops;
}

async function renderPage(): Promise<void> {
  render(TammaAiPanel);
  render(GithubAppPanel, { props: { pollMs: 60_000 } });
  await screen.findByTestId("tamma-ai-connection");
  await screen.findByTestId("github-app-connect");
}

/** Completes a pending sign-in through the real poll and returns the toast. */
async function finishSignIn(login: Record<string, unknown>): Promise<string | null> {
  ui.notice = null;
  tammaAi.login = normalizeBrainLogin({ login_id: "login-1", status: "pending", user_code: "AB-CD" });
  expect(login["login_id"]).toBe("login-1");
  await tammaAi.pollLogin();
  // `pollLogin` sets the notice; read it back without the narrowing from the reset above.
  return (ui.notice as { message: string } | null)?.message ?? null;
}

beforeEach(() => {
  i18n.setLocale("en");
  tammaAi.reset();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  tammaAi.reset();
  ui.notice = null;
});

describe("the account page tells one story", () => {
  it("signed out: says so, GitHub can't connect, and no signed-in toast", async () => {
    const login = { login_id: "login-1", status: "denied", reason: "user_denied" };
    serve({ ...base, signedIn: false }, login);
    await renderPage();
    expect(screen.getByTestId("tamma-ai-connection")).toHaveAttribute("data-phase", "signedOut");
    expect(screen.getByTestId("tamma-ai-connection")).toHaveTextContent("Not in use. Planning on this computer.");
    expect(screen.getByTestId("tamma-ai-registered")).toHaveTextContent("Not linked");
    expect(screen.queryByTestId("tamma-ai-signed-in")).toBeNull();
    expect(screen.getByTestId("github-app-connect")).toBeDisabled();
    expect(screen.getByTestId("github-app-blocked")).toHaveTextContent("Sign in to Tamma AI first.");
    expect(screen.queryByTestId("github-app-fix")).toBeNull();
    expect(await finishSignIn(login)).toBeNull();
  });

  it("signed in, not linked (Tamma AI off): no 'Computer connected: No' riddle, a Link button, and an honest toast", async () => {
    const login = { login_id: "login-1", status: "completed", email: "ada@example.com", seat_tier: "pro", tamma_ai_enabled: true, device_registered: false };
    serve({ ...base }, login);
    await renderPage();
    expect(screen.getByTestId("tamma-ai-signed-in")).toHaveTextContent("Signed in · Pro plan");
    expect(screen.getByTestId("tamma-ai-connection")).toHaveTextContent("Signed in. This computer isn't linked yet.");
    expect(screen.getByTestId("tamma-ai-registered")).toHaveTextContent("Not linked");
    expect(screen.getByTestId("tamma-ai-link-why")).toHaveTextContent("Tamma AI was off when you signed in, so this computer wasn't linked. Linking turns Tamma AI on.");
    expect(screen.getByTestId("tamma-ai-link-button")).toHaveTextContent("Accept, turn on Tamma AI and link this computer");
    expect(screen.getByTestId("tamma-ai-link-button")).toBeEnabled();
    expect(screen.getByTestId("github-app-connect")).toBeDisabled();
    expect(screen.getByTestId("github-app-blocked")).toHaveAttribute("data-blocker", "notLinked");
    expect(screen.getByTestId("github-app-fix")).toHaveTextContent("Accept, turn on Tamma AI, link this computer and connect GitHub");
    // Nothing switched modes on its own.
    expect(tammaAi.status?.enabled).toBe(false);
    expect(await finishSignIn(login)).toBe("Signed in to Tamma AI, but this computer isn't linked yet.");
  });

  it("signed in and linked, planning on this computer: GitHub waits for Tamma AI to be turned on", async () => {
    const login = { login_id: "login-1", status: "completed", email: "ada@example.com", device_registered: true };
    serve({ ...base, registered: true, consent: true }, login);
    await renderPage();
    expect(screen.getByTestId("tamma-ai-connection")).toHaveTextContent("Linked. Tamma AI is off, so planning happens on this computer.");
    expect(screen.getByTestId("tamma-ai-registered")).toHaveTextContent("Linked");
    expect(screen.queryByTestId("tamma-ai-link")).toBeNull();
    expect(screen.getByTestId("github-app-connect")).toBeDisabled();
    expect(screen.getByTestId("github-app-blocked")).toHaveTextContent("Turn on Tamma AI first.");
    expect(screen.getByTestId("github-app-fix")).toHaveTextContent("Turn on Tamma AI and connect GitHub");
    expect(await finishSignIn(login)).toBe("Signed in to Tamma AI as ada@example.com");
  });

  it("linked with Tamma AI on: connected, and Connect GitHub is enabled", async () => {
    const login = { login_id: "login-1", status: "completed", email: "ada@example.com", device_registered: true };
    serve({ ...base, enabled: true, registered: true, consent: true }, login);
    await renderPage();
    expect(screen.getByTestId("tamma-ai-connection")).toHaveTextContent("Connected to Tamma AI");
    expect(screen.getByTestId("tamma-ai-registered")).toHaveTextContent("Linked");
    expect(screen.getByTestId("tamma-ai-revoke")).toBeInTheDocument();
    expect(screen.getByTestId("github-app-connect")).toBeEnabled();
    expect(screen.queryByTestId("github-app-blocked")).toBeNull();
    expect(screen.queryByTestId("github-app-fix")).toBeNull();
    expect(await finishSignIn(login)).toBe("Signed in to Tamma AI as ada@example.com");
  });

  it("registration failed: shows a plain reason (never the server's text) and the toast says so", async () => {
    const login = { login_id: "login-1", status: "completed", email: "ada@example.com", device_registered: false, detail: "BRAIN.UNREACHABLE" };
    const f = { ...base, enabled: true, consent: true, registerFails: "BRAIN.UNREACHABLE" };
    serve(f, login);
    await renderPage();
    expect(await finishSignIn(login)).toBe("Signed in to Tamma AI, but this computer couldn't be linked.");
    await waitFor(() => expect(screen.getByTestId("tamma-ai-connection")).toHaveAttribute("data-phase", "linkFailed"));
    expect(screen.getByTestId("tamma-ai-connection")).toHaveTextContent("Signed in. This computer couldn't be linked.");
    expect(screen.getByTestId("tamma-ai-link-error")).toHaveTextContent("Couldn't link this computer. Tamma AI couldn't be reached.");
    expect(screen.getByTestId("github-app-connect")).toBeDisabled();
    expect(screen.getByTestId("github-app-blocked")).toHaveAttribute("data-blocker", "linkFailed");

    // Trying again from the page fails the same way, still without the server's words.
    await fireEvent.click(screen.getByTestId("tamma-ai-link-button"));
    await waitFor(() => expect(screen.getByTestId("tamma-ai-link-error")).toHaveAttribute("data-code", "BRAIN.UNREACHABLE"));
    const page = document.body.textContent ?? "";
    expect(page).not.toContain("QX-77");
    expect(page).not.toContain("refused:");
  });

  it("an expired seat that can't be renewed says sign in again, not 'Signed in'", async () => {
    serve({ ...base, enabled: true, registered: true, consent: true, expiresAtMs: NOW - 86_400_000, refreshable: false });
    await renderPage();
    expect(screen.getByTestId("tamma-ai-connection")).toHaveTextContent("Your sign-in expired. Sign in again.");
    expect(screen.getByTestId("tamma-ai-expired")).toHaveTextContent("Sign in again");
    expect(screen.getByTestId("tamma-ai-sign-in")).toHaveTextContent("Sign in again");
    expect(screen.queryByTestId("tamma-ai-signed-in")).toBeNull();
    expect(screen.getByTestId("tamma-ai-registered")).toHaveTextContent("Not linked");
    expect(screen.getByTestId("github-app-connect")).toBeDisabled();
    expect(screen.getByTestId("github-app-blocked")).toHaveAttribute("data-blocker", "expired");
  });

  it("another computer's sign-in: says so and offers no sign out or unlink", async () => {
    serve({ ...base, enabled: true, registered: true, consent: true, borrowed: true });
    await renderPage();
    expect(screen.getByTestId("tamma-ai-connection")).toHaveTextContent("Connected to Tamma AI");
    expect(screen.getByTestId("tamma-ai-borrowed")).toHaveTextContent("This app is using another computer's Tamma AI sign-in");
    expect(screen.getByTestId("tamma-ai-signed-in")).toBeInTheDocument();
    expect(screen.queryByTestId("tamma-ai-sign-out")).toBeNull();
    expect(screen.queryByTestId("tamma-ai-revoke")).toBeNull();
  });

  it("another computer's sign-in, expired or signed out: no sign-in button", async () => {
    serve({ ...base, enabled: true, registered: true, consent: true, borrowed: true, expiresAtMs: NOW - 86_400_000, refreshable: false });
    await renderPage();
    expect(screen.getByTestId("tamma-ai-expired")).toBeInTheDocument();
    expect(screen.getByTestId("tamma-ai-borrowed")).toBeInTheDocument();
    expect(screen.queryByTestId("tamma-ai-sign-in")).toBeNull();
    expect(screen.queryByTestId("tamma-ai-sign-out")).toBeNull();
    cleanup();
    vi.restoreAllMocks();
    tammaAi.reset();
    serve({ ...base, signedIn: false, borrowed: true });
    await renderPage();
    expect(screen.getByTestId("tamma-ai-borrowed")).toBeInTheDocument();
    expect(screen.queryByTestId("tamma-ai-sign-in")).toBeNull();
  });

  it("one GitHub button turns Tamma AI on, accepts the notice shown, links, then continues to GitHub", async () => {
    const f = { ...base };
    const ops = serve(f);
    await renderPage();
    expect(screen.getByTestId("github-app-notice")).toBeInTheDocument();
    await fireEvent.click(screen.getByTestId("github-app-fix"));
    await screen.findByTestId("github-app-connecting");
    const names = ops.map((o) => o.op).filter((o) => o !== "brain_status" && o !== "brain_github_status" && o !== "lawh_hosted_status");
    expect(names).toEqual(["brain_configure", "brain_workflow_consent", "brain_device_register", "brain_github_connect_start"]);
    expect(screen.getByTestId("tamma-ai-connection")).toHaveTextContent("Connected to Tamma AI");
  });

  it("a stale seat refused while linking reads as expired", async () => {
    serve({ ...base, enabled: true, consent: true, registerFails: "BRAIN.UNAUTHORIZED" });
    await renderPage();
    await fireEvent.click(screen.getByTestId("tamma-ai-link-button"));
    await waitFor(() => expect(screen.getByTestId("tamma-ai-connection")).toHaveAttribute("data-phase", "expired"));
    expect(screen.queryByTestId("tamma-ai-signed-in")).toBeNull();
    expect(screen.getByTestId("github-app-blocked")).toHaveAttribute("data-blocker", "expired");
  });
});

describe("review follow-ups", () => {
  it("a rejected sign-in stays rejected while a new sign-in is pending, and toasts the rejection", async () => {
    const login = { login_id: "login-1", status: "completed", email: "ada@example.com", device_registered: false, detail: "BRAIN.UNAUTHORIZED" };
    serve({ ...base, enabled: true, consent: true }, login);
    await renderPage();
    expect(await finishSignIn(login)).toBe("Tamma AI didn't accept this sign-in. Sign in again.");
    await waitFor(() => expect(screen.getByTestId("tamma-ai-connection")).toHaveAttribute("data-phase", "expired"));
    // Starting another sign-in shows its code, not the rejected session's "Signed in" card.
    tammaAi.login = normalizeBrainLogin({ login_id: "login-2", status: "pending", user_code: "EF-GH" });
    expect(await screen.findByTestId("tamma-ai-user-code")).toHaveTextContent("EF-GH");
    expect(screen.queryByTestId("tamma-ai-signed-in")).toBeNull();
    expect(screen.getByTestId("tamma-ai-connection")).toHaveAttribute("data-phase", "expired");
    // A reconnect keeps it; it still applies only to that session.
    tammaAi.reset({ keepLinkFailure: true });
    await tammaAi.refresh();
    expect(tammaAi.account.phase).toBe("expired");
  });

  it("notices a sign-in expiring while the page is open", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      serve({ ...base, enabled: true, registered: true, consent: true, expiresAtMs: Date.now() + 5_000, refreshable: false });
      await tammaAi.refresh();
      expect(tammaAi.account.phase).toBe("ready");
      await vi.advanceTimersByTimeAsync(6_000);
      expect(tammaAi.account.phase).toBe("expired");
      expect(tammaAi.account.githubBlocker).toBe("expired");
    } finally {
      vi.useRealTimers();
    }
  });

  it("a waiting GitHub attempt offers only Cancel once the account can't use it", async () => {
    const waiting = { ...ghOff, connect: { connect_id: "ghc-9", status: "waiting", install_url: INSTALL, needs_code: true } };
    const f = { ...base, enabled: true, registered: true, consent: true };
    vi.spyOn(daemon, "request").mockImplementation((async (_cmd: string, args: { op?: DaemonOp }) => {
      if (args.op?.op === "brain_github_status") return waiting;
      if (args.op?.op === "brain_status") return statusOf(f);
      return null;
    }) as typeof daemon.request);
    await tammaAi.refresh();
    render(GithubAppPanel, { props: { pollMs: 60_000 } });
    expect(await screen.findByTestId("github-app-code")).toBeInTheDocument();
    f.expiresAtMs = Date.now() - 1;
    f.refreshable = false;
    await tammaAi.refresh();
    await waitFor(() => expect(screen.getByTestId("github-app-blocked")).toHaveAttribute("data-blocker", "expired"));
    expect(screen.queryByTestId("github-app-code")).toBeNull();
    expect(screen.queryByTestId("github-app-open")).toBeNull();
    expect(screen.getByTestId("github-app-cancel")).toBeInTheDocument();
  });

  it("the combined GitHub action says which step failed when turning Tamma AI on fails", async () => {
    const f = { ...base, registered: true, consent: true };
    const ops = serve(f);
    const real = vi.mocked(daemon.request).getMockImplementation()!;
    vi.mocked(daemon.request).mockImplementation((async (cmd: string, args: { op?: DaemonOp }) => {
      if (args.op?.op === "brain_configure") {
        ops.push(args.op);
        throw new TransportError("BRAIN.UNREACHABLE", "upstream said QX-77");
      }
      return real(cmd as never, args as never);
    }) as typeof daemon.request);
    await renderPage();
    await fireEvent.click(screen.getByTestId("github-app-fix"));
    expect(await screen.findByTestId("github-app-fix-error")).toHaveTextContent("Tamma AI couldn't be reached.");
    expect(screen.getByTestId("tamma-ai-link-error")).toHaveAttribute("data-code", "BRAIN.UNREACHABLE");
    expect(screen.getByTestId("tamma-ai-mode")).toHaveAttribute("data-mode", "free_basic_local");
    expect(ops.some((o) => o.op === "brain_github_connect_start")).toBe(false);
    expect(document.body.textContent).not.toContain("QX-77");
  });

  it("turning Tamma AI on then failing to link leaves Tamma AI on, says so, and doesn't open GitHub", async () => {
    const f = { ...base, consent: true, registerFails: "BRAIN.FORBIDDEN" };
    const ops = serve(f);
    await renderPage();
    await fireEvent.click(screen.getByTestId("github-app-fix"));
    await waitFor(() => expect(screen.getByTestId("tamma-ai-connection")).toHaveAttribute("data-phase", "linkFailed"));
    expect(screen.getByTestId("tamma-ai-mode")).toHaveAttribute("data-mode", "paid_tamma_ai");
    expect(screen.getByTestId("github-app-fix-error")).toHaveTextContent("Tamma AI didn't accept this computer.");
    expect(ops.some((o) => o.op === "brain_github_connect_start")).toBe(false);
  });

  it("an unmapped sign-in failure shows a code, never the server's message", async () => {
    vi.spyOn(daemon, "request").mockImplementation((async (_cmd: string, args: { op?: DaemonOp }) => {
      if (args.op?.op === "brain_status") return statusOf({ ...base, signedIn: false });
      if (args.op?.op === "brain_login_start") throw new TransportError("AUTH.PORTAL_REFUSED", "portal says QX-77 for ada@example.com");
      if (args.op?.op === "brain_github_status") return ghOff;
      return null;
    }) as typeof daemon.request);
    await renderPage();
    await fireEvent.click(screen.getByTestId("tamma-ai-sign-in"));
    expect(await screen.findByTestId("tamma-ai-guidance")).toHaveTextContent("Couldn't complete (AUTH.PORTAL_REFUSED). Try again.");
    expect(document.body.textContent).not.toContain("QX-77");
    expect(document.body.textContent).not.toContain("ada@example.com");
  });
});


describe("deriveAccount", () => {
  const st = (f: Partial<Fake>) => normalizeBrainStatus(statusOf({ ...base, ...f }));
  /** Derives with a failure recorded against the same session. */
  const derive = (f: Partial<Fake>, code: string | null) => {
    const status = st(f);
    return deriveAccount(status, code ? linkFailureFor(status, code) : null, NOW);
  };

  it("derives each phase and what blocks GitHub from one input", () => {
    const rows: [Partial<Fake>, string | null, string, string | null][] = [
      [{ signedIn: false }, null, "signedOut", "signedOut"],
      [{}, null, "notLinked", "notLinked"],
      [{ entitled: false }, null, "notLinked", "notEntitled"],
      [{ registered: true, consent: true }, null, "linkedLocal", "off"],
      [{ enabled: true, registered: true, consent: true }, null, "ready", null],
      [{ enabled: true }, "BRAIN.RATE_LIMITED", "linkFailed", "linkFailed"],
      [{ enabled: true, registered: true, consent: true }, "BRAIN.RATE_LIMITED", "ready", null],
      // Linked, but turning Tamma AI on failed: still linked-local, and the error stays.
      [{ registered: true, consent: true }, "BRAIN.UNREACHABLE", "linkedLocal", "off"],
      [{ expiresAtMs: NOW - 1, refreshable: false }, null, "expired", "expired"],
      // An expired seat that tammad can renew is still signed in.
      [{ expiresAtMs: NOW - 1, refreshable: true }, null, "notLinked", "notLinked"],
      [{}, "BRAIN.NOT_SIGNED_IN", "expired", "expired"],
      // A paid seat that chose Lite, registered there only: GitHub updates need the full Brain.
      [{ enabled: true, registered: true, consent: true, engine: "lite", fullRegistered: false }, null, "ready", "notLinked"],
      [{ enabled: true, registered: true, consent: true, engine: "lite", fullRegistered: true }, null, "ready", null],
    ];
    for (const [f, code, phase, blocker] of rows) {
      const a = derive(f, code);
      expect([a.phase, a.githubBlocker], JSON.stringify({ f, code })).toEqual([phase, blocker]);
    }
    expect(deriveAccount(null).phase).toBe("unknown");
    expect(deriveAccount(null).githubBlocker).toBe("unknown");
  });

  it("links a Lite-only paid seat with the full Brain for GitHub updates", async () => {
    const f: Fake = { ...base, enabled: true, registered: true, consent: true, engine: "lite", fullRegistered: false };
    const ops = serve(f);
    await tammaAi.refresh();
    expect(tammaAi.account.githubFixable).toBe(true);
    expect(await tammaAi.link()).toBe(true);
    expect(ops.filter((o) => o.op === "brain_device_register")).toHaveLength(1);
    expect(tammaAi.account.githubBlocker).toBeNull();
  });

  it("shows a registration that failed after choosing an engine as a link failure", async () => {
    const f: Fake = { ...base, enabled: true, consent: true, registerFails: "BRAIN.RATE_LIMITED" };
    serve(f);
    await tammaAi.refresh();
    await tammaAi.setEngine("lite");
    expect(tammaAi.account.phase).toBe("linkFailed");
    expect(tammaAi.account.linkErrorCode).toBe("BRAIN.RATE_LIMITED");
    f.registerFails = null;
    f.registered = true;
    await tammaAi.setEngine("full");
    expect(tammaAi.account.phase).toBe("ready");
    expect(tammaAi.account.linkErrorCode).toBeNull();
  });

  it("names the engine in use only once linked with Tamma AI on", () => {
    const ready = { enabled: true, registered: true, consent: true };
    expect(derive(ready, null).engine).toBe("full");
    expect(derive({ ...ready, engine: "lite" }, null).engine).toBe("lite");
    expect(derive({ registered: true, consent: true, engine: "lite" }, null).engine).toBeNull();
    expect(derive({ enabled: true, engine: "lite" }, null).engine).toBeNull();
    expect(derive({ ...ready, signedIn: false }, null).engine).toBeNull();
    expect(deriveAccount(null).engine).toBeNull();
  });

  it("maps failures to fixed reasons and drops codes that aren't stable codes", () => {
    expect(linkErrorKey("BRAIN.UNREACHABLE")).toBe("tammaAi.link.err.offline");
    expect(linkErrorKey("BRAIN.FORBIDDEN")).toBe("tammaAi.link.err.refused");
    expect(linkErrorKey("ENTITLEMENT.TAMMA_AI_REQUIRED")).toBe("tammaAi.link.err.plan");
    expect(linkErrorKey("BRAIN.WHATEVER")).toBe("tammaAi.link.err.other");
    expect(safeCode("BRAIN.PROTOCOL")).toBe("BRAIN.PROTOCOL");
    expect(safeCode("token=abc ada@example.com")).toBeNull();
    const a = derive({ enabled: true }, "Bearer abc.def");
    expect(a.phase).toBe("linkFailed");
    expect(a.linkErrorCode).toBe("BRAIN.LOCAL_STATE");
    expect(derive({ registered: true, consent: true }, "BRAIN.UNREACHABLE").linkError).toBe("tammaAi.link.err.offline");
  });

  it("applies a failure only to the session it was made with", () => {
    const old = st({});
    const rejected = linkFailureFor(old, "BRAIN.UNAUTHORIZED");
    expect(deriveAccount(old, rejected, NOW).phase).toBe("expired");
    // A new sign-in (new expiry) is not tainted by the old rejection.
    expect(deriveAccount(st({ expiresAtMs: NOW + 7_200_000 }), rejected, NOW).phase).toBe("notLinked");
  });

  it("never says signed in and linked unless both are true", () => {
    expect(signInToast(derive({}, null), "ada@example.com")?.key).toBe("tammaAi.signIn.notLinked");
    expect(signInToast(derive({ enabled: true }, "BRAIN.TIMEOUT"), null)?.key).toBe("tammaAi.signIn.linkFailed");
    expect(signInToast(derive({ enabled: true }, "BRAIN.UNAUTHORIZED"), null)?.key).toBe("tammaAi.signIn.rejected");
    expect(signInToast(derive({ enabled: true, registered: true, consent: true }, null), null)?.key).toBe("tammaAi.signIn.confirmedNoEmail");
    expect(signInToast(deriveAccount(null), "ada@example.com")).toBeNull();
    expect(signInToast(derive({ signedIn: false }, null), null)).toBeNull();
  });
});
