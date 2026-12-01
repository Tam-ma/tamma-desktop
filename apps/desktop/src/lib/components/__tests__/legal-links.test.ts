/**
 * Privacy policy, terms and "your data" links: present in About, in Settings, next to the list
 * of what Tamma AI receives (both places that list is shown) and in the Tamma AI account box.
 * Each points at the exact published page and opens in the system browser through the host's
 * checked `open_external` command, exactly once.
 */
import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { tammaAi } from "../../brain/brain.svelte";
import { en } from "../../i18n/catalog.en";
import { i18n } from "../../i18n/i18n.svelte";
import { LEGAL_LINKS, PRIVACY_POLICY_URL, TERMS_URL, YOUR_DATA_URL } from "../../legal/links";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";
import Composer from "../canvas/Composer.svelte";
import TammaAiPanel from "../prefs/TammaAiPanel.svelte";
import SettingsView from "../settings/SettingsView.svelte";

const PRIVACY = "https://tamma.dev/privacy";
const TERMS = "https://tamma.dev/terms";
const YOUR_DATA = "https://desktop.tamma.dev/account#your-data";

/** Asserts the link's address and that clicking it asks the host to open exactly that address once. */
async function expectOpens(testId: string, url: string, label: string): Promise<void> {
  const link = await screen.findByTestId(testId);
  expect(link.tagName).toBe("A");
  expect(link).toHaveAttribute("href", url);
  expect(link).toHaveAttribute("target", "_blank");
  expect(link).toHaveAttribute("rel", "noopener noreferrer");
  expect(link).toHaveTextContent(label);
  const spy = vi.spyOn(daemon, "request");
  await userEvent.click(link);
  expect(spy.mock.calls.filter((c) => c[0] === "open_external")).toEqual([["open_external", { url }]]);
  spy.mockRestore();
}

describe("legal link addresses", () => {
  it("point at the exact published pages", () => {
    expect(PRIVACY_POLICY_URL).toBe(PRIVACY);
    expect(TERMS_URL).toBe(TERMS);
    expect(YOUR_DATA_URL).toBe(YOUR_DATA);
    expect(Object.values(LEGAL_LINKS).map((l) => [l.id, l.url])).toEqual([
      ["privacy", PRIVACY],
      ["terms", TERMS],
      ["your-data", YOUR_DATA],
    ]);
  });

  it("use plain-English labels", () => {
    expect(en["legal.privacy"]).toBe("Privacy policy");
    expect(en["legal.terms"]).toBe("Terms");
    expect(en["legal.yourData"]).toBe("Download my data / Delete my account");
  });
});

describe("legal links in the app", () => {
  beforeEach(async () => {
    localStorage.clear();
    i18n.setLocale("en");
    tammaAi.reset();
    await daemon.start(new DemoTransport({ replyDelayMs: 0 }));
  });
  afterEach(() => {
    cleanup();
    daemon.stop();
    tammaAi.reset();
    vi.restoreAllMocks();
  });

  it("About shows the privacy policy and terms", async () => {
    ui.setSettingsSection("about");
    render(SettingsView);
    const about = await screen.findByTestId("settings-about");
    expect(within(about).getByTestId("legal-links-about")).toBeInTheDocument();
    await expectOpens("legal-privacy-about", PRIVACY, "Privacy policy");
    await expectOpens("legal-terms-about", TERMS, "Terms");
  });

  it("Settings keeps the privacy policy and terms in reach on every page", async () => {
    ui.setSettingsSection("appearance", "theme");
    render(SettingsView);
    const nav = await screen.findByRole("complementary", { name: "Settings sections" });
    expect(within(nav).getByTestId("legal-links-settings")).toBeInTheDocument();
    await expectOpens("legal-privacy-settings", PRIVACY, "Privacy policy");
    await expectOpens("legal-terms-settings", TERMS, "Terms");
  });

  it("the Tamma AI notice links the privacy policy next to the list of what is sent", async () => {
    render(TammaAiPanel);
    await userEvent.click(await screen.findByRole("radio", { name: "Tamma AI" }));
    const consent = await screen.findByTestId("tamma-ai-consent");
    expect(within(consent).getByText(en["tammaAi.workflowNotice"])).toBeInTheDocument();
    expect(within(consent).getByTestId("legal-privacy-consent")).toBeInTheDocument();
    await expectOpens("legal-privacy-consent", PRIVACY, "Privacy policy");
  });

  it("the message box notice links the privacy policy next to the list of what is sent", async () => {
    await tammaAi.setEnabled(true);
    vi.spyOn(daemon, "sendOrc").mockResolvedValue(null);
    render(Composer);
    await userEvent.type(screen.getByRole("textbox"), "Fix the counter");
    await userEvent.click(screen.getByRole("button", { name: "Send" }));
    const notice = (await screen.findByText(en["tammaAi.workflowNotice"])).closest("section");
    expect(notice).not.toBeNull();
    expect(within(notice as HTMLElement).getByTestId("legal-privacy-composer-consent")).toBeInTheDocument();
    await expectOpens("legal-privacy-composer-consent", PRIVACY, "Privacy policy");
  });

  it("the account box links to download or delete your data, signed in or out", async () => {
    render(TammaAiPanel);
    await screen.findByTestId("tamma-ai-signed-in");
    expect(within(screen.getByTestId("tamma-ai-account")).getByTestId("legal-your-data-account")).toBeInTheDocument();
    await expectOpens("legal-your-data-account", YOUR_DATA, "Download my data / Delete my account");

    await tammaAi.signOut();
    await waitFor(() => expect(screen.getByTestId("tamma-ai-sign-in")).toBeInTheDocument());
    await expectOpens("legal-your-data-account", YOUR_DATA, "Download my data / Delete my account");
  });
});
