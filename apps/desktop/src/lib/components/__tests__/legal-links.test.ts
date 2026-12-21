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
import { LEGAL_LINKS, PRIVACY_POLICY_URL, TAMMA_AI_SENT_ITEMS, TERMS_URL, YOUR_DATA_URL } from "../../legal/links";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";
import Composer from "../canvas/Composer.svelte";
import TammaAiPanel from "../prefs/TammaAiPanel.svelte";
import SettingsView from "../settings/SettingsView.svelte";

const PRIVACY = "https://tamma.dev/privacy";
const TERMS = "https://tamma.dev/terms";
const YOUR_DATA = "https://desktop.tamma.dev/account#your-data";

/**
 * The exact list of what Tamma AI receives, in the privacy policy's order. Changing it here means
 * the published policy (tamma.dev/privacy) must change too, and the other way round.
 */
const SENT_INTRO = "Only if you turn on Tamma AI and agree here, your computer sends it:";
const SENT = [
  "your request: what you type or paste when you ask for work, with the first 256 characters as its title and up to 4,000 more characters as its summary, plus any labels you add. Before sending, the app replaces recognisable credentials (such as API keys and tokens) with [REDACTED], always replaces your own home folder with ~, and removes other people’s user names from home-folder paths it recognises.",
  "results: whether each step’s tests, lint and review passed or failed",
  "fingerprints and sizes: the type, SHA-256 fingerprint and size of what each step produced, never its content",
  "step labels and failure reasons: short labels and reason codes from a fixed list",
  "random identifiers for your computer and for tracking each request and its work, your computer’s public signing key and its fingerprint, and the name of the playbook used. Tamma AI does not link these to your name",
  "timestamps: the exact time of each request, used to reject replayed requests",
  "the app version, used to tell you when an update is required",
  "a device name: “Tamma Desktop”, unless you give the device another name from the command line",
];
const SENT_NEVER =
  "Tamma AI never reads your code or files. It never receives your repository, files, diffs, the output of your AI tools or your computer’s name. Anything you type or paste into a request, including file paths, is sent with it after the clean-up described above.";

/** The rendered notice says exactly the pinned intro and items, in order. */
function expectSentList(container: HTMLElement, place: string): void {
  const notice = within(container).getByTestId(`tamma-ai-sent-${place}`);
  expect(within(notice).getByText(SENT_INTRO)).toBeInTheDocument();
  const items = within(within(notice).getByTestId(`tamma-ai-sent-list-${place}`)).getAllByRole("listitem");
  expect(items.map((li) => li.textContent?.trim())).toEqual(SENT);
  expect(within(notice).getByTestId(`tamma-ai-sent-never-${place}`)).toHaveTextContent(SENT_NEVER);
}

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

  it("the list of what Tamma AI receives is pinned word for word", () => {
    expect(en["tammaAi.sent.intro"]).toBe(SENT_INTRO);
    expect(TAMMA_AI_SENT_ITEMS.map((k) => en[k])).toEqual(SENT);
    expect(SENT).toHaveLength(8);
    expect(en["tammaAi.sent.never"]).toBe(SENT_NEVER);
    // Not sent today, so never listed.
    expect(SENT.join(" ")).not.toMatch(/autonomy|tools and models|you have set up/i);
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
    expectSentList(consent, "consent");
    expect(within(consent).getByTestId("legal-privacy-consent")).toBeInTheDocument();
    await expectOpens("legal-privacy-consent", PRIVACY, "Privacy policy");
  });

  it("the message box notice links the privacy policy next to the list of what is sent", async () => {
    await tammaAi.setEnabled(true);
    vi.spyOn(daemon, "enqueueChat").mockResolvedValue(undefined);
    render(Composer);
    await userEvent.type(screen.getByRole("textbox"), "Fix the counter");
    await userEvent.click(screen.getByRole("button", { name: "Send" }));
    const notice = (await screen.findByText(SENT_INTRO)).closest("section");
    expect(notice).not.toBeNull();
    expectSentList(notice as HTMLElement, "composer-consent");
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
