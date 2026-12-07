/**
 * Wave 16B against the demo daemon: one-click browser sign-in in the Tamma AI panel. "Sign in"
 * starts the device flow inside tammad, the panel opens the verification link in the system
 * browser, shows a manual link and user code, polls until approved,
 * then shows the plan, Upgrade / Manage plan and Sign out. The op spy proves only a label or
 * login id ever leaves the WebView, and no device code / seat value / refresh value comes back.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { tammaAi } from "../../brain/brain.svelte";
import { accountUrl, guidanceFor, normalizeBrainLogin, normalizeBrainStatus, safeLink } from "../../brain/tamma-ai";
import { i18n } from "../../i18n/i18n.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";
import App from "../../../App.svelte";
import TammaAiPanel from "../prefs/TammaAiPanel.svelte";

function opsSent(spy: ReturnType<typeof vi.spyOn>): Record<string, unknown>[] {
  return spy.mock.calls.filter((c: unknown[]) => c[0] === "daemon_call").map((c: unknown[]) => (c[1] as { op: Record<string, unknown> }).op);
}

async function repliesOf(spy: ReturnType<typeof vi.spyOn>): Promise<string> {
  const out = await Promise.all(spy.mock.results.map((r: { value: unknown }) => Promise.resolve(r.value).catch(() => null)));
  return JSON.stringify(out);
}

describe("Wave 16B sign-in normalizers", () => {
  it("keeps only https or loopback-http links", () => {
    expect(safeLink("https://desktop.tamma.dev/device?user_code=AB-CD")).toBe("https://desktop.tamma.dev/device?user_code=AB-CD");
    expect(safeLink("http://127.0.0.1:8787/device")).toBe("http://127.0.0.1:8787/device");
    expect(safeLink("http://localhost:3000/x")).toBe("http://localhost:3000/x");
    expect(safeLink("http://[::1]:9/x")).toBe("http://[::1]:9/x");
    expect(safeLink("http://desktop.example/device")).toBeNull();
    expect(safeLink("javascript:alert(1)")).toBeNull();
    expect(safeLink("data:text/html,hi")).toBeNull();
    expect(safeLink("https://user:pw@desktop.tamma.dev/")).toBeNull();
    expect(safeLink(42)).toBeNull();
    expect(accountUrl("https://desktop.tamma.dev")).toBe("https://desktop.tamma.dev/account");
    expect(accountUrl("ftp://desktop.tamma.dev")).toBeNull();
  });

  it("reads sign-in views defensively", () => {
    const l = normalizeBrainLogin({
      login_id: "login-1",
      status: "pending",
      user_code: "TAMA-D3MO",
      verification_uri: "javascript:alert(1)",
      verification_uri_complete: "https://desktop.tamma.dev/device?user_code=TAMA-D3MO",
      expires_at_ms: 5,
      seat_tier: "platinum",
    });
    expect(l?.verificationUri).toBeNull();
    expect(l?.verificationUriComplete).toContain("https://");
    expect(l?.seatTier).toBeNull();
    expect(normalizeBrainLogin({ login_id: "x", status: "weird" })).toBeNull();
    expect(normalizeBrainLogin(null)).toBeNull();
    const st = normalizeBrainStatus({ signed_in: false, tamma_ai_entitled: true, auth_url: "http://evil.example", active_login: { login_id: "l", status: "completed" } });
    expect(st.entitled).toBe(false);
    expect(st.authUrl).toBe("");
    expect(st.activeLogin?.status).toBe("completed");
    expect(guidanceFor("BRAIN.NOT_SIGNED_IN")).toBe("signin");
  });
});

describe("Wave 16B Tamma AI sign-in panel", () => {
  beforeEach(async () => {
    i18n.setLocale("en");
    tammaAi.reset();
    tammaAi.pollMs = 5;
    await daemon.start(new DemoTransport({ replyDelayMs: 0 }));
  });
  afterEach(() => {
    cleanup();
    daemon.stop();
    tammaAi.reset();
    vi.restoreAllMocks();
  });

  it("opens Manage plan and a new-window link through the native browser command", async () => {
    render(App, { props: { transport: new DemoTransport({ replyDelayMs: 0 }) } });
    render(TammaAiPanel);
    const manage = await screen.findByTestId("tamma-ai-manage-plan");
    const spy = vi.spyOn(daemon, "request");
    await userEvent.click(manage);
    expect(spy).toHaveBeenCalledWith("open_external", { url: "https://desktop.tamma.dev/account" });
    for (const init of [{ ctrlKey: true }, { metaKey: true }, { shiftKey: true }, { button: 1 }]) {
      spy.mockClear();
      const event = new MouseEvent("button" in init ? "auxclick" : "click", { ...init, bubbles: true, cancelable: true });
      manage.dispatchEvent(event);
      expect(event.defaultPrevented).toBe(true);
      expect(spy).toHaveBeenCalledExactlyOnceWith("open_external", { url: "https://desktop.tamma.dev/account" });
    }
    spy.mockClear();
    const rightClick = new MouseEvent("auxclick", { button: 2, bubbles: true, cancelable: true });
    manage.dispatchEvent(rightClick);
    expect(rightClick.defaultPrevented).toBe(false);
    expect(spy).not.toHaveBeenCalled();

    const anchor = document.createElement("a");
    anchor.href = "https://github.com/login/device";
    anchor.target = "_blank";
    document.body.append(anchor);
    try {
      const event = new MouseEvent("click", { bubbles: true, cancelable: true });
      anchor.dispatchEvent(event);
      expect(event.defaultPrevented).toBe(true);
      expect(spy).toHaveBeenCalledWith("open_external", { url: anchor.href });
    } finally {
      anchor.remove();
    }
  });

  it("starts the device flow and opens the complete verification URL on one click", async () => {
    render(TammaAiPanel);
    await screen.findByTestId("tamma-ai-signed-in");
    await tammaAi.signOut();
    tammaAi.pollMs = 60_000;
    const spy = vi.spyOn(daemon, "request");
    await userEvent.click(screen.getByTestId("tamma-ai-sign-in"));
    expect(opsSent(spy).map(op => op["op"])).toContain("brain_login_start");
    expect(spy).toHaveBeenCalledWith("open_external", { url: "https://desktop.tamma.dev/device?user_code=TAMA-D3MO" });
    expect(screen.getByTestId("tamma-ai-account")).toHaveTextContent("https://desktop.tamma.dev/device and enter this code");
  });

  it("displays and copies the full manual verification address without the prefilled code", async () => {
    const user = userEvent.setup();
    render(TammaAiPanel);
    await screen.findByTestId("tamma-ai-signed-in");
    await tammaAi.signOut();
    const page = "https://portal.example:8443/device?tenant=acme";
    const complete = page + "&user_code=AB-CD";
    const pending = { login_id: "self-hosted", status: "pending", user_code: "AB-CD", verification_uri_complete: complete };
    tammaAi.login = normalizeBrainLogin({ ...pending, verification_uri: page });
    const account = screen.getByTestId("tamma-ai-account");
    await waitFor(() => expect(account).toHaveTextContent(`Go to ${page} and enter this code`));
    expect(account).not.toHaveTextContent(complete);
    await user.click(screen.getByRole("button", { name: "Copy address" }));
    expect(await navigator.clipboard.readText()).toBe(page);

    tammaAi.login = normalizeBrainLogin(pending);
    await waitFor(() => expect(screen.queryByRole("button", { name: "Copy address" })).toBeNull());
    expect(account).not.toHaveTextContent(page);
    expect(screen.getByTestId("tamma-ai-verify-link")).toHaveAttribute("href", complete);
  });

  it("uses the native broker for browser launches throughout the frontend", () => {
    const sources = import.meta.glob<string>(["/src/**/*.{ts,svelte}", "!/src/**/*.test.ts"], { eager: true, query: "?raw", import: "default" });
    expect(Object.entries(sources).filter(([, source]) => /\bwindow\s*\.\s*open\s*\(/.test(source)).map(([path]) => path)).toEqual([]);
  });

  it("signs out, signs in through the browser flow and shows the plan", async () => {
    const spy = vi.spyOn(daemon, "request");
    render(TammaAiPanel);
    await waitFor(() => expect(screen.getByTestId("tamma-ai-signed-in")).toHaveTextContent("Signed in · Pro plan"));
    const manage = screen.getByTestId("tamma-ai-manage-plan");
    expect(manage).toHaveAttribute("href", "https://desktop.tamma.dev/account");
    expect(manage).toHaveAttribute("target", "_blank");
    expect(manage).toHaveAttribute("rel", "noopener noreferrer");

    // Turn Tamma AI on so the approved sign-in auto-registers the device.
    await userEvent.click(screen.getByRole("radio", { name: "Tamma AI" }));
    await waitFor(() => expect(screen.getByTestId("tamma-ai-mode")).toHaveAttribute("data-mode", "paid_tamma_ai"));

    await userEvent.click(screen.getByRole("button", { name: "Sign out" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Sign in" })).toBeInTheDocument());
    expect(screen.getByTestId("tamma-ai-connection")).toHaveTextContent("Not signed in");
    expect(screen.getByTestId("tamma-ai-account")).toHaveTextContent("tamma ai login");

    // Slow the poller down so the pending state can be inspected deterministically.
    tammaAi.pollMs = 60_000;
    await userEvent.click(screen.getByRole("button", { name: "Sign in" }));
    await waitFor(() => expect(screen.getByTestId("tamma-ai-user-code")).toHaveTextContent("TAMA-D3MO"));
    const link = screen.getByTestId("tamma-ai-verify-link");
    expect(link).toHaveAttribute("href", "https://desktop.tamma.dev/device?user_code=TAMA-D3MO");
    expect(link).toHaveAttribute("target", "_blank");
    expect(link).toHaveAttribute("rel", "noopener noreferrer");
    expect(screen.getByTestId("tamma-ai-sign-in-pending")).toHaveTextContent("Finish signing in in your browser");

    // The demo user approves on the second poll.
    await tammaAi.pollLogin();
    await tammaAi.pollLogin();
    await waitFor(() => expect(screen.getByTestId("tamma-ai-signed-in")).toHaveTextContent("Pro plan"));
    expect(tammaAi.login?.status).toBe("completed");
    expect(tammaAi.login?.deviceRegistered).toBe(true);
    await waitFor(() => expect(screen.getByTestId("tamma-ai-connection")).toHaveTextContent("Connected to Tamma AI"));
    expect(screen.queryByTestId("tamma-ai-user-code")).toBeNull();

    const allowed = new Set(["op", "tamma_ai_enabled", "label", "device_id", "login_id"]);
    const sent = opsSent(spy);
    expect(sent.map((o) => o["op"])).toEqual(expect.arrayContaining(["brain_logout", "brain_login_start", "brain_login_status"]));
    for (const op of sent) for (const k of Object.keys(op)) expect(allowed.has(k), `${String(op["op"])}.${k}`).toBe(true);
    const replies = await repliesOf(spy);
    for (const banned of ["device_code", "seat_jwt", "refresh_token"]) expect(replies).not.toContain(banned);
  });

  it("polls automatically until approved", async () => {
    render(TammaAiPanel);
    await waitFor(() => expect(screen.getByTestId("tamma-ai-signed-in")).toBeInTheDocument());
    await tammaAi.signOut();
    await tammaAi.signIn();
    await waitFor(() => expect(screen.getByTestId("tamma-ai-signed-in")).toHaveTextContent("Pro plan"));
    expect(tammaAi.login?.status).toBe("completed");
    // Tamma AI is off: signed in, but the device was not registered (no Brain contact).
    expect(tammaAi.status?.registered).toBe(false);
  });

  it("cancels a pending sign-in and can start again", async () => {
    render(TammaAiPanel);
    await waitFor(() => expect(screen.getByTestId("tamma-ai-signed-in")).toBeInTheDocument());
    await tammaAi.signOut();
    tammaAi.pollMs = 60_000;
    await userEvent.click(screen.getByRole("button", { name: "Sign in" }));
    await waitFor(() => expect(screen.getByTestId("tamma-ai-user-code")).toBeInTheDocument());
    await userEvent.click(screen.getByRole("button", { name: "Cancel sign-in" }));
    await waitFor(() => expect(screen.getByTestId("tamma-ai-sign-in-result")).toHaveAttribute("data-status", "cancelled"));
    expect(screen.getByTestId("tamma-ai-sign-in-result")).toHaveTextContent("Sign-in cancelled.");
    expect(screen.getByRole("button", { name: "Sign in" })).toBeEnabled();
  });

  it("renders the sign-in flow in Arabic (RTL)", async () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    try {
      render(TammaAiPanel);
      await waitFor(() => expect(screen.getByTestId("tamma-ai-signed-in")).toHaveTextContent("خطة احترافية"));
      expect(screen.getByRole("button", { name: "تسجيل الخروج" })).toBeInTheDocument();
      expect(screen.getByTestId("tamma-ai-manage-plan")).toHaveTextContent("إدارة الخطة");
      await tammaAi.signOut();
      tammaAi.pollMs = 60_000;
      await userEvent.click(screen.getByRole("button", { name: "تسجيل الدخول إلى Tamma Desktop" }));
      await waitFor(() => expect(screen.getByTestId("tamma-ai-sign-in-pending")).toHaveTextContent("أكمل تسجيل الدخول في متصفحك"));
      expect(screen.getByTestId("tamma-ai-user-code")).toHaveAttribute("dir", "ltr");
      expect(document.documentElement.dir).toBe("rtl");
    } finally {
      i18n.setExperimental([]);
      i18n.setLocale("en");
    }
  });

  it("shows the real denial reason and only says declined in the browser on user denial", async () => {
    render(TammaAiPanel);
    await screen.findByTestId("tamma-ai-signed-in");
    await tammaAi.signOut();

    const cases: Array<{ reason: string | null; expected: string; isBrowserDecline: boolean }> = [
      { reason: "user_denied", expected: "Sign-in was declined in the browser.", isBrowserDecline: true },
      { reason: "device_revoked", expected: "previously signed out", isBrowserDecline: false },
      { reason: "device_key_conflict", expected: "key conflicted", isBrowserDecline: false },
      { reason: "device_limit_reached", expected: "limit of connected computers", isBrowserDecline: false },
      { reason: "account_disabled", expected: "account isn't active", isBrowserDecline: false },
      { reason: "email_in_use", expected: "already belongs to another Tamma account", isBrowserDecline: false },
      { reason: null, expected: "Sign-in wasn't approved", isBrowserDecline: false },
    ];

    for (const c of cases) {
      tammaAi.login = normalizeBrainLogin({
        login_id: "login-reason",
        status: "denied",
        ...(c.reason ? { reason: c.reason } : {}),
      });
      const el = await screen.findByTestId("tamma-ai-sign-in-result");
      await waitFor(() => expect(el).toHaveTextContent(c.expected));
      if (!c.isBrowserDecline) {
        expect(el.textContent).not.toContain("declined in the browser");
      }
    }
  });

  it("shows the plain reconnecting note and opens the new browser link when sign-in restarts after revocation", async () => {
    render(TammaAiPanel);
    await screen.findByTestId("tamma-ai-signed-in");
    await tammaAi.signOut();
    tammaAi.pollMs = 60_000;

    const spy = vi.spyOn(daemon, "request");
    await userEvent.click(screen.getByTestId("tamma-ai-sign-in"));
    await waitFor(() => expect(screen.getByTestId("tamma-ai-user-code")).toHaveTextContent("TAMA-D3MO"));
    spy.mockClear();

    const rotatedUrl = "https://desktop.tamma.dev/device?user_code=NEW1-CODE";
    spy.mockImplementationOnce(async (cmd, args) => {
      if (cmd === "daemon_call" && (args as { op: { op: string } }).op.op === "brain_login_status") {
        return {
          login_id: tammaAi.login?.loginId,
          status: "pending",
          reason: "device_revoked",
          user_code: "NEW1-CODE",
          verification_uri: "https://desktop.tamma.dev/device",
          verification_uri_complete: rotatedUrl,
          expires_at_ms: Date.now() + 600_000,
        };
      }
      return null as never;
    });

    await tammaAi.pollLogin();
    await waitFor(() =>
      expect(screen.getByTestId("tamma-ai-sign-in-note")).toHaveTextContent(
        "This computer was signed out before; connecting it again…",
      ),
    );
    expect(screen.getByTestId("tamma-ai-user-code")).toHaveTextContent("NEW1-CODE");
    expect(spy).toHaveBeenCalledWith("open_external", { url: rotatedUrl });
  });

  it("focuses the window and shows a confirmation notice on completed sign-in, but not on failed or denied sign-in", async () => {
    ui.notice = null;
    render(TammaAiPanel);
    await screen.findByTestId("tamma-ai-signed-in");
    await tammaAi.signOut();
    tammaAi.pollMs = 60_000;

    const spy = vi.spyOn(daemon, "request");
    await userEvent.click(screen.getByTestId("tamma-ai-sign-in"));
    await waitFor(() => expect(screen.getByTestId("tamma-ai-user-code")).toBeInTheDocument());
    spy.mockClear();

    // Denied sign-in must NOT focus the window or show signed-in notice.
    spy.mockImplementationOnce(async () => ({
      login_id: tammaAi.login?.loginId,
      status: "denied",
      reason: "user_denied",
    }) as never);
    await tammaAi.pollLogin();
    await waitFor(() => expect(screen.getByTestId("tamma-ai-sign-in-result")).toHaveAttribute("data-status", "denied"));
    expect(spy).not.toHaveBeenCalledWith("focus_main_window", expect.anything());
    expect(ui.notice).toBeNull();

    // Failed sign-in must NOT focus the window or show signed-in notice.
    await userEvent.click(screen.getByTestId("tamma-ai-sign-in"));
    await waitFor(() => expect(screen.getByTestId("tamma-ai-user-code")).toBeInTheDocument());
    spy.mockClear();
    spy.mockImplementationOnce(async () => ({
      login_id: tammaAi.login?.loginId,
      status: "failed",
      detail: "BRAIN.UNREACHABLE",
    }) as never);
    await tammaAi.pollLogin();
    await waitFor(() => expect(screen.getByTestId("tamma-ai-sign-in-result")).toHaveAttribute("data-status", "failed"));
    expect(spy).not.toHaveBeenCalledWith("focus_main_window", expect.anything());
    expect(ui.notice).toBeNull();

    // Completed sign-in focuses the window and shows a notice that matches the page.
    await userEvent.click(screen.getByTestId("tamma-ai-sign-in"));
    await waitFor(() => expect(screen.getByTestId("tamma-ai-user-code")).toBeInTheDocument());
    spy.mockClear();
    spy.mockImplementationOnce(async () => ({
      login_id: tammaAi.login?.loginId,
      status: "completed",
      email: "ada@example.com",
      seat_tier: "pro",
      tamma_ai_enabled: true,
      device_registered: false,
    }) as never);
    // tammad now reports the new session (Tamma AI off, so not linked).
    spy.mockImplementationOnce(async () => ({
      signed_in: true,
      email: "ada@example.com",
      seat_tier: "pro",
      tamma_ai_entitled: true,
      tamma_ai_enabled: false,
      device_registered: false,
    }) as never);
    await tammaAi.pollLogin();
    await waitFor(() => expect(spy).toHaveBeenCalledWith("focus_main_window", {}));
    // Tamma AI is off in the demo, so the computer wasn't linked: the toast says exactly that.
    expect(ui.notice).toEqual({ level: "info", message: "Signed in to Tamma AI, but this computer isn't linked yet." });
  });
});
