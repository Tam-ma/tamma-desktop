/**
 * A separate Antigravity account on agy 1.5.22+: signing in with the code from the Google page,
 * and keeping agy up to date only when the person asks. The pasted code goes to tammad once and
 * is never shown, kept in the field, or sent anywhere else.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { normalizeLogin } from "../../usage/provider-setup";
import ProviderSetup from "../usage/ProviderSetup.svelte";
import AgyUpdates from "../settings/providers/AgyUpdates.svelte";
import ProviderAuthenticationSection from "../settings/providers/ProviderAuthenticationSection.svelte";
import { normalizeDetection, normalizeProviderInstance } from "../settings/providers/providerStatus";

vi.mock("../../shell/open-external", () => ({ openExternal: vi.fn(async () => {}) }));
import { openExternal } from "../../shell/open-external";

const GOOGLE =
  "https://accounts.google.com/o/oauth2/auth?client_id=app&response_type=code&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&state=st-1";

type Op = Record<string, unknown>;
const ops = (spy: ReturnType<typeof vi.spyOn>): Op[] =>
  spy.mock.calls.filter((c: unknown[]) => c[0] === "daemon_call").map((c: unknown[]) => (c[1] as { op: Op }).op);

function locales(): readonly ("en" | "ar")[] {
  i18n.setExperimental(["arabic"]);
  return ["en", "ar"];
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.mocked(openExternal).mockClear();
  i18n.setLocale("en");
  i18n.setExperimental([]);
});

describe("signing in with the code from the Google page", () => {
  it("reads whether a sign-in waits for a code", () => {
    expect(normalizeLogin({ login_id: "l", status: "pending", awaiting_code: true })?.awaitingCode).toBe(true);
    expect(normalizeLogin({ login_id: "l", status: "pending", awaiting_code: "yes" })?.awaitingCode).toBe(false);
    expect(normalizeLogin({ login_id: "l", status: "pending" })?.awaitingCode).toBe(false);
  });

  for (const locale of ["en", "ar"] as const) {
    it(`opens the Google page once, sends the code once and never keeps it (${locale})`, async () => {
      locales();
      i18n.setLocale(locale);
      const waiting = { login_id: "l1", instance_id: "agy-work", status: "pending", verification_uri: GOOGLE, awaiting_code: true, detail: "x" };
      const checking = { ...waiting, awaiting_code: false };
      const spy = vi.spyOn(daemon, "request").mockImplementation(async (_m, params) => {
        const op = (params as { op: Op }).op;
        if (op["op"] === "provider_login_start") return { login: waiting, started: true };
        if (op["op"] === "provider_login_submit_code") return { login: checking };
        return { login: checking };
      });
      render(ProviderSetup, { props: { instanceId: "agy-work", pollMs: 10_000, initialLogin: true, onClose: () => {} } });
      const input = await screen.findByTestId("login-code-input");
      await waitFor(() => expect(openExternal).toHaveBeenCalledTimes(1));
      expect(openExternal).toHaveBeenCalledWith(GOOGLE);
      expect(screen.getByTestId("login-code-entry")).toHaveTextContent(i18n.t("providerSetup.code.note"));
      expect(screen.getByRole("button", { name: i18n.t("providerSetup.code.open") })).toBeInTheDocument();

      await userEvent.type(input, "4/canary-code");
      await userEvent.click(screen.getByRole("button", { name: i18n.t("providerSetup.code.submit") }));
      await waitFor(() => expect(screen.getByTestId("login-code-checking")).toHaveTextContent(i18n.t("providerSetup.code.checking")));

      const submitted = ops(spy).filter((o) => o["op"] === "provider_login_submit_code");
      expect(submitted).toEqual([{ op: "provider_login_submit_code", login_id: "l1", code: "4/canary-code" }]);
      // Only the submit carries it; the page never shows it.
      expect(ops(spy).filter((o) => JSON.stringify(o).includes("canary"))).toHaveLength(1);
      expect(document.body.innerHTML).not.toContain("canary");
      expect(screen.queryByTestId("login-code-input")).toBeNull();
      expect(openExternal).toHaveBeenCalledTimes(1);
    });
  }

  it("clears the field even when tammad refuses the code", async () => {
    const waiting = { login_id: "l1", instance_id: "agy-work", status: "pending", verification_uri: GOOGLE, awaiting_code: true, detail: "x" };
    vi.spyOn(daemon, "request").mockImplementation(async (_m, params) => {
      const op = (params as { op: Op }).op;
      if (op["op"] === "provider_login_submit_code") throw new Error("that doesn't look like the code from the Google page; copy it again");
      return { login: waiting, started: true };
    });
    render(ProviderSetup, { props: { instanceId: "agy-work", pollMs: 10_000, initialLogin: true, onClose: () => {} } });
    const input = (await screen.findByTestId("login-code-input")) as HTMLInputElement;
    await userEvent.type(input, "not a canary code");
    await userEvent.click(screen.getByTestId("login-code-submit"));
    expect(await screen.findByRole("alert")).toHaveTextContent("copy it again");
    expect(input.value).toBe("");
    expect(document.body.innerHTML).not.toContain("canary");
  });

  for (const locale of ["en", "ar"] as const) {
    it(`says how to sign in instead of naming a terminal command (${locale})`, () => {
      locales();
      i18n.setLocale(locale);
      vi.spyOn(daemon, "request").mockResolvedValue({});
      const instance = normalizeProviderInstance({ instance_id: "agy-work", driver: "antigravity", display_name: "Antigravity", account_home: "isolated" })!;
      const detection = normalizeDetection({ driver: "antigravity", installed: true, binary_name: "agy", auth_state: "required", login_flow: "code" })!;
      render(ProviderAuthenticationSection, { props: { instance, detection, onRefreshDetection: async () => {} } });
      expect(screen.getByTestId("provider-code-sign-in")).toHaveTextContent(i18n.t("provider.codeSignIn.hint"));
      expect(screen.queryByText(/acp --login/)).toBeNull();
      expect(screen.getByTestId("provider-signin-btn")).toBeInTheDocument();
    });
  }
});

describe("keeping agy up to date", () => {
  for (const locale of ["en", "ar"] as const) {
    it(`shows the version and a newer listed one, and updates only when pressed (${locale})`, async () => {
      locales();
      i18n.setLocale(locale);
      let installed = "1.5.16";
      const spy = vi.spyOn(daemon, "request").mockImplementation(async (_m, params) => {
        const op = (params as { op: Op }).op;
        if (op["op"] === "provider_agy_update") {
          installed = "1.5.22";
          return { updated: true, installed };
        }
        return { installed, latest_listed: "1.5.22", newer_listed: installed !== "1.5.22" };
      });
      const onUpdated = vi.fn(async () => {});
      render(AgyUpdates, { props: { instanceId: "agy-work", onUpdated } });
      await waitFor(() => expect(screen.getByTestId("agy-version")).toHaveTextContent("agy 1.5.16"));
      expect(screen.getByTestId("agy-newer")).toHaveTextContent(i18n.t("agy.newer", { version: "1.5.22" }));
      expect(screen.getByTestId("agy-updates")).toHaveTextContent(i18n.t("agy.updateNote"));
      expect(ops(spy).map((o) => o["op"])).toEqual(["provider_agy_version"]);

      await userEvent.click(screen.getByRole("button", { name: i18n.t("agy.update") }));
      await waitFor(() => expect(screen.getByTestId("agy-updated")).toHaveTextContent(i18n.t("agy.updated", { version: "1.5.22" })));
      expect(ops(spy).filter((o) => o["op"] === "provider_agy_update")).toEqual([{ op: "provider_agy_update", instance_id: "agy-work" }]);
      expect(screen.queryByTestId("agy-newer")).toBeNull();
      expect(onUpdated).toHaveBeenCalledTimes(1);
    });
  }

  it("shows no hint when nothing newer is listed", async () => {
    vi.spyOn(daemon, "request").mockResolvedValue({ installed: "1.5.22", latest_listed: "1.5.16", newer_listed: false });
    render(AgyUpdates, { props: { instanceId: "agy-work" } });
    await waitFor(() => expect(screen.getByTestId("agy-version")).toHaveTextContent("agy 1.5.22"));
    expect(screen.queryByTestId("agy-newer")).toBeNull();
  });
});
