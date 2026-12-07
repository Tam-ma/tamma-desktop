/**
 * The Juice card on the Connectors page: browser sign-in, API key fallback,
 * sign out, and every way a sign-in can fail. No test talks to Juice.
 */
import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../../../App.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { en } from "../../i18n/catalog.en";
import { ar } from "../../i18n/catalog.ar";
import { TransportError } from "../../ipc/transport";
import { ui } from "../../stores/ui.svelte";

/** Not a real key: a fixed test value in the shape the daemon accepts. */
const FAKE_KEY = "ms_live_fixture-not-a-real-key";
const AUTHORIZE = "https://auth.example.test/authorize?state=fixture";

type Wire = { connected: boolean; method: string | null; sign_in: string; sign_in_error: string | null; sign_in_message: string | null; store_available: boolean };

class JuiceTransport extends DemoTransport {
  wire: Wire = { connected: false, method: null, sign_in: "idle", sign_in_error: null, sign_in_message: null, store_available: true };
  sent: Record<string, unknown>[] = [];
  opened: string[] = [];
  authorizeUrl: unknown = AUTHORIZE;
  /** What the browser sign-in becomes on the next status check. */
  afterBrowser: Partial<Wire> | null = null;
  failStatus: TransportError | null = null;
  failStart: TransportError | null = null;
  failKey: TransportError | null = null;

  constructor() {
    super({ replyDelayMs: 0 });
  }

  names(): unknown[] {
    return this.sent.map((op) => op["op"]);
  }

  override async request(command: string, args: Record<string, unknown>): Promise<any> {
    if (command === "open_external") {
      this.opened.push(String(args["url"]));
      return null;
    }
    const op = command === "daemon_call" ? (args["op"] as Record<string, unknown>) : null;
    if (!op || !String(op["op"]).startsWith("connector_juice_")) return super.request(command as never, args as never);
    this.sent.push(op);
    switch (op["op"]) {
      case "connector_juice_status":
        if (this.failStatus) throw this.failStatus;
        if (this.wire.sign_in === "waiting" && this.afterBrowser) {
          this.wire = { ...this.wire, ...this.afterBrowser };
          this.afterBrowser = null;
        }
        return this.wire;
      case "connector_juice_sign_in_start":
        if (this.failStart) throw this.failStart;
        this.wire = { ...this.wire, sign_in: "waiting", sign_in_error: null, sign_in_message: null };
        return { authorize_url: this.authorizeUrl, status: this.wire };
      case "connector_juice_sign_in_cancel":
        this.wire = { ...this.wire, sign_in: "failed", sign_in_error: "cancelled", sign_in_message: "The sign-in was cancelled." };
        return this.wire;
      case "connector_juice_key_set":
        if (this.failKey) throw this.failKey;
        this.wire = { ...this.wire, connected: true, method: "api_key", sign_in: "idle" };
        return this.wire;
      default:
        this.wire = { ...this.wire, connected: false, method: null, sign_in: "idle" };
        return this.wire;
    }
  }
}

async function openCard(transport: JuiceTransport): Promise<HTMLElement> {
  render(App, { props: { transport } });
  await waitFor(() => expect(screen.getByTestId("orc-stream")).toBeInTheDocument());
  ui.showSettings("connectors");
  const card = await screen.findByTestId("connector-juice");
  await waitFor(() => expect(card.dataset["state"]).not.toBe("loading"));
  return card;
}

const REASONS = ["unreachable", "not_supported", "denied", "bad_callback", "timed_out", "exchange", "store", "invalid_key", "key_refused", "key_unchecked"] as const;

describe("Juice connector card", () => {
  beforeEach(() => {
    localStorage.clear();
    ui.load();
    ui.zen = false;
    ui.closeView();
    ui.notice = null;
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it("signs in through the browser and shows the connection once Juice approves", async () => {
    const transport = new JuiceTransport();
    const card = await openCard(transport);
    expect(card).toHaveTextContent(en["connectors.juice.description"]);
    expect(card.dataset["state"]).toBe("idle");

    transport.afterBrowser = { connected: true, method: "oauth", sign_in: "idle" };
    await userEvent.click(within(card).getByTestId("juice-sign-in"));
    await waitFor(() => expect(transport.opened).toEqual([AUTHORIZE]));
    expect(await within(card).findByTestId("juice-connected", {}, { timeout: 4000 })).toHaveTextContent(en["connectors.juice.connectedBrowser"]);
    expect(within(card).queryByTestId("juice-waiting")).not.toBeInTheDocument();

    // Once connected the card stops asking.
    const asked = transport.sent.length;
    await new Promise((resolve) => setTimeout(resolve, 1700));
    expect(transport.sent.length).toBe(asked);
  }, 15000);

  it("lets the person cancel a browser sign-in without showing an error", async () => {
    const transport = new JuiceTransport();
    const card = await openCard(transport);
    await userEvent.click(within(card).getByTestId("juice-sign-in"));
    expect(await within(card).findByTestId("juice-waiting")).toHaveTextContent(en["connectors.juice.waiting"]);
    await userEvent.click(within(card).getByTestId("juice-cancel"));
    await waitFor(() => expect(within(card).getByTestId("juice-sign-in")).toBeInTheDocument());
    expect(transport.names()).toContain("connector_juice_sign_in_cancel");
    expect(within(card).queryByTestId("juice-error")).not.toBeInTheDocument();
  });

  it.each(REASONS)("shows why a sign-in failed: %s", async (reason) => {
    const transport = new JuiceTransport();
    transport.wire = { ...transport.wire, sign_in: "failed", sign_in_error: reason, sign_in_message: "daemon text" };
    const card = await openCard(transport);
    expect(within(card).getByTestId("juice-error")).toHaveTextContent(en[`connectors.juice.error.${reason}`]);
    expect(within(card).getByTestId("juice-error")).toHaveAttribute("role", "alert");
    expect(ar[`connectors.juice.error.${reason}`]).not.toBe(en[`connectors.juice.error.${reason}`]);
    // The person can always try again.
    expect(within(card).getByTestId("juice-sign-in")).toBeEnabled();
  });

  it("falls back to the daemon's sentence for a reason this version does not know", async () => {
    const transport = new JuiceTransport();
    transport.wire = { ...transport.wire, sign_in: "failed", sign_in_error: "future_reason", sign_in_message: "A newer reason." };
    const card = await openCard(transport);
    expect(within(card).getByTestId("juice-error")).toHaveTextContent("A newer reason.");
  });

  it("still says the sign-in failed when the daemon gives no reason at all", async () => {
    const transport = new JuiceTransport();
    transport.wire = { ...transport.wire, sign_in: "failed" };
    const card = await openCard(transport);
    expect(within(card).getByTestId("juice-error")).toHaveTextContent(en["connectors.juice.error.exchange"]);
  });

  it("refuses a sign-in page that is not a secure web link and never opens it", async () => {
    const transport = new JuiceTransport();
    transport.authorizeUrl = "http://auth.example.test/authorize";
    const card = await openCard(transport);
    await userEvent.click(within(card).getByTestId("juice-sign-in"));
    expect(await within(card).findByTestId("juice-error")).toHaveTextContent(en["connectors.juice.error.not_supported"]);
    expect(transport.opened).toEqual([]);
    expect(transport.names()).toContain("connector_juice_sign_in_cancel");
  });

  it("shows the daemon's reason when a browser sign-in cannot start", async () => {
    const transport = new JuiceTransport();
    transport.failStart = new TransportError("CONNECTOR.JUICE.SIGN_IN", "Juice could not be reached. Check your connection and try again.");
    const card = await openCard(transport);
    await userEvent.click(within(card).getByTestId("juice-sign-in"));
    expect(await within(card).findByTestId("juice-error")).toHaveTextContent("Juice could not be reached");
    expect(transport.opened).toEqual([]);
  });

  it("connects with an API key, never shows the key again, and signs out after a confirmation", async () => {
    const transport = new JuiceTransport();
    const card = await openCard(transport);
    await userEvent.click(within(card).getByTestId("juice-use-key"));
    const field = within(card).getByTestId("juice-key") as HTMLInputElement;
    expect(field.type).toBe("password");
    expect(within(card).getByTestId("juice-key-save")).toBeDisabled();
    await userEvent.type(field, FAKE_KEY);
    await userEvent.click(within(card).getByTestId("juice-key-save"));

    expect(await within(card).findByTestId("juice-connected")).toHaveTextContent(en["connectors.juice.connectedKey"]);
    expect(transport.sent.find((op) => op["op"] === "connector_juice_key_set")).toEqual({ op: "connector_juice_key_set", key: FAKE_KEY });
    expect(document.body.innerHTML).not.toContain(FAKE_KEY);
    expect(within(card).queryByTestId("juice-key")).not.toBeInTheDocument();

    await userEvent.click(within(card).getByTestId("juice-sign-out"));
    await userEvent.click(within(card).getByTestId("juice-sign-out-cancel"));
    expect(transport.names()).not.toContain("connector_juice_sign_out");
    await userEvent.click(within(card).getByTestId("juice-sign-out"));
    await userEvent.click(within(card).getByTestId("juice-sign-out-confirm"));
    await waitFor(() => expect(within(card).getByTestId("juice-sign-in")).toBeInTheDocument());
    expect(transport.names()).toContain("connector_juice_sign_out");
  });

  it("scrubs a refused key from the error and clears the field", async () => {
    const transport = new JuiceTransport();
    transport.failKey = new TransportError("CONNECTOR.JUICE.SIGN_IN", `Juice did not accept ${FAKE_KEY}`);
    const card = await openCard(transport);
    await userEvent.click(within(card).getByTestId("juice-use-key"));
    await userEvent.type(within(card).getByTestId("juice-key"), FAKE_KEY);
    await userEvent.click(within(card).getByTestId("juice-key-save"));

    const shown = await within(card).findByTestId("juice-error");
    expect(shown).toHaveTextContent("Juice did not accept [redacted]");
    expect(document.body.innerHTML).not.toContain(FAKE_KEY);
    expect((within(card).getByTestId("juice-key") as HTMLInputElement).value).toBe("");

    await userEvent.click(within(card).getByTestId("juice-key-cancel"));
    expect(within(card).queryByTestId("juice-key")).not.toBeInTheDocument();
  });

  it("says so when this computer has no keychain, and offers no sign-in", async () => {
    const transport = new JuiceTransport();
    transport.wire = { ...transport.wire, store_available: false };
    const card = await openCard(transport);
    expect(within(card).getByTestId("juice-no-store")).toHaveTextContent(en["connectors.juice.noStore"]);
    expect(within(card).queryByTestId("juice-sign-in")).not.toBeInTheDocument();
    expect(within(card).queryByTestId("juice-use-key")).not.toBeInTheDocument();
  });

  it("shows a load error when the status cannot be read", async () => {
    const transport = new JuiceTransport();
    transport.failStatus = new TransportError("DAEMON.RPC_ERROR", "the daemon is busy");
    render(App, { props: { transport } });
    await waitFor(() => expect(screen.getByTestId("orc-stream")).toBeInTheDocument());
    ui.showSettings("connectors");
    const card = await screen.findByTestId("connector-juice");
    const note = await within(card).findByTestId("juice-error");
    expect(note).toHaveTextContent("the daemon is busy");
    // Quiet: the page's own load error is the one alert.
    expect(note).toHaveAttribute("role", "status");
    expect(card.dataset["state"]).toBe("loading");
    expect(within(card).queryByTestId("juice-sign-in")).not.toBeInTheDocument();
  });

  it("stops asking when a status check fails during a browser sign-in", async () => {
    const transport = new JuiceTransport();
    const card = await openCard(transport);
    await userEvent.click(within(card).getByTestId("juice-sign-in"));
    await within(card).findByTestId("juice-waiting");
    transport.failStatus = new TransportError("DAEMON.RPC_ERROR", "the daemon is busy");
    expect(await within(card).findByTestId("juice-error", {}, { timeout: 4000 })).toHaveTextContent("the daemon is busy");
    const asked = transport.sent.length;
    await new Promise((resolve) => setTimeout(resolve, 1700));
    expect(transport.sent.length).toBe(asked);
  }, 15000);
});
