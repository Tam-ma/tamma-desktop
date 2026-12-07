/**
 * Private secret cards and account keys: values are typed into masked fields, sent once,
 * cleared, and never shown again; only "set" and the last 4 characters come back.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { describeDestination, keyStoreReady, looksLikeOnePasswordReference, NO_KEY_STORE_NOTE, parseSecretEnv, parseSecretRequests } from "../../secrets/secrets";
import { daemon } from "../../stores/daemon.svelte";
import SecretRequestCard from "../right/SecretRequestCard.svelte";
import AccountSecrets from "../settings/providers/AccountSecrets.svelte";

const MARKER = "ui-secret-marker-7788";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function card(extra: Record<string, unknown> = {}) {
  return parseSecretRequests({
    requests: [
      {
        request_id: "sr_1",
        project_id: "p1",
        role: "implementer",
        kind: "deliver",
        label: "Cloudflare API token",
        reason: "Needed to deploy the Worker.",
        url: "https://dash.cloudflare.com/profile/api-tokens",
        delivery: "secret_ref",
        ...extra,
      },
    ],
  })[0]!;
}

describe("parsing", () => {
  it("keeps metadata only and drops unsafe links", () => {
    const [r] = parseSecretRequests({
      requests: [
        { request_id: "a", kind: "deliver", label: "x", reason: "y", url: "javascript:alert(1)", value: MARKER },
        { request_id: "b", kind: "bogus" },
      ],
    });
    expect(r?.url).toBeNull();
    expect(JSON.stringify(r)).not.toContain(MARKER);
    const vars = parseSecretEnv({ vars: [{ name: "GLM_API_KEY", set: true, last4: "longer-than-4", value: MARKER }] });
    expect(vars[0]?.last4).toBeNull();
    expect(JSON.stringify(vars)).not.toContain(MARKER);
    expect(looksLikeOnePasswordReference("op://Dev/Api/token")).toBe(true);
    expect(looksLikeOnePasswordReference("op://Dev/Api")).toBe(false);
    expect(
      describeDestination({ target: "github_secret", name: "T", repo: "acme/app", org: null, environment: null, worker: null, path: null }),
    ).toBe("GitHub secret T in acme/app");
    expect(keyStoreReady({ providers: [{ id: "os_keychain", status: "ready" }] })).toBe(true);
    expect(keyStoreReady({ providers: [{ id: "os_keychain", status: "unavailable" }] })).toBe(false);
    expect(keyStoreReady(null)).toBeNull();
    expect(NO_KEY_STORE_NOTE).toMatch(/private file only you can read/);
  });
});

describe("SecretRequestCard", () => {
  it("sends the typed value once and clears the field", async () => {
    const answer = vi.spyOn(daemon, "answerSecretRequest").mockResolvedValue({ status: "saved", message: null });
    render(SecretRequestCard, { request: card() });
    expect(screen.getByText(/The implementer agent asked for this/)).toBeTruthy();
    expect(screen.getByText(/one-time handle, never the value/)).toBeTruthy();
    const input = screen.getByLabelText("Cloudflare API token") as HTMLInputElement;
    expect(input.type).toBe("password");
    await userEvent.type(input, MARKER);
    await userEvent.click(screen.getByRole("button", { name: "Send to the agent" }));
    await waitFor(() => expect(answer).toHaveBeenCalledWith("sr_1", { value: MARKER, addToGitignore: false }));
    expect(input.value).toBe("");
    expect(document.body.textContent).not.toContain(MARKER);
  });

  it("declines without sending anything", async () => {
    const answer = vi.spyOn(daemon, "answerSecretRequest").mockResolvedValue({ status: "declined", message: null });
    render(SecretRequestCard, { request: card() });
    await userEvent.click(screen.getByRole("button", { name: "Not now" }));
    expect(answer).toHaveBeenCalledWith("sr_1", { decline: true });
  });

  it("asks before saving a value the agent holds, with no field to type into", async () => {
    const answer = vi.spyOn(daemon, "answerSecretRequest").mockResolvedValue({ status: "saved", message: null });
    render(SecretRequestCard, {
      request: card({ kind: "approve_save", delivery: null, destination: { target: "github_secret", name: "DEPLOY_TOKEN", repo: "acme/app" } }),
    });
    expect(document.querySelector('input[type="password"]')).toBeNull();
    expect(screen.getByText(/Save it as GitHub secret DEPLOY_TOKEN in acme\/app/)).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: "Save it" }));
    expect(answer).toHaveBeenCalledWith("sr_1", { approve: true, addToGitignore: false });
  });

  it("will not write a project file git doesn't ignore unless you allow adding it", async () => {
    const answer = vi.spyOn(daemon, "answerSecretRequest").mockResolvedValue({ status: "saved", message: null });
    render(SecretRequestCard, {
      request: card({ kind: "save", delivery: null, file_ignored: false, destination: { target: "file", name: "API_KEY", path: ".env.local" } }),
    });
    await userEvent.type(screen.getByLabelText("Cloudflare API token"), MARKER);
    const save = screen.getByRole("button", { name: "Save" }) as HTMLButtonElement;
    expect(save.disabled).toBe(true);
    await userEvent.click(screen.getByRole("checkbox"));
    expect(save.disabled).toBe(false);
    await userEvent.click(save);
    expect(answer).toHaveBeenCalledWith("sr_1", { value: MARKER, addToGitignore: true });
  });

  it("can point at a 1Password item instead", async () => {
    const answer = vi.spyOn(daemon, "answerSecretRequest").mockResolvedValue({ status: "saved", message: null });
    render(SecretRequestCard, { request: card() });
    await userEvent.click(screen.getByRole("button", { name: "Use a 1Password item instead" }));
    await userEvent.type(screen.getByPlaceholderText("op://vault/item/field"), "op://Dev/Cloudflare/token");
    await userEvent.click(screen.getByRole("button", { name: "Send to the agent" }));
    expect(answer).toHaveBeenCalledWith("sr_1", { provider: "one_password", reference: "op://Dev/Cloudflare/token", addToGitignore: false });
  });
});

describe("a failed save", () => {
  it("stays on screen with its message until dismissed", async () => {
    vi.spyOn(daemon, "request").mockImplementation((async (_: unknown, args: { op: { op: string } }) =>
      args.op.op === "secret_request_answer"
        ? { request_id: "sr_1", status: "failed", message: "gh is not signed in." }
        : { requests: [] }) as never);
    daemon.secretRequests = [card()];
    daemon.failedSecretRequests = [];
    render(SecretRequestCard, { request: card() });
    await userEvent.type(screen.getByLabelText("Cloudflare API token"), MARKER);
    await userEvent.click(screen.getByRole("button", { name: "Send to the agent" }));
    await waitFor(() => expect(daemon.failedSecretRequests).toHaveLength(1));
    expect(daemon.secretRequests).toHaveLength(0);
    // The pane renders the kept card in place of the closed one.
    cleanup();
    render(SecretRequestCard, { request: daemon.failedSecretRequests[0]! });
    expect(screen.getByRole("alert").textContent).toBe("gh is not signed in.");
    expect(screen.getByText("Not saved")).toBeTruthy();
    expect(document.querySelector('input[type="password"]')).toBeNull();
    expect(document.body.textContent).not.toContain(MARKER);
    await userEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    expect(daemon.failedSecretRequests).toHaveLength(0);
  });
});

describe("a failed save while the list refreshes", () => {
  it("keeps the card even when the failure event emptied the list first", async () => {
    vi.spyOn(daemon, "request").mockImplementation((async (_: unknown, args: { op: { op: string } }) => {
      if (args.op.op !== "secret_request_answer") return { requests: [] };
      // SECRET.STORE.FAILED refreshed the list before the answer came back.
      daemon.secretRequests = [];
      return { request_id: "sr_1", status: "failed", message: "wrangler is not signed in." };
    }) as never);
    daemon.secretRequests = [card()];
    daemon.failedSecretRequests = [];
    const out = await daemon.answerSecretRequest("sr_1", { value: MARKER });
    expect(out.status).toBe("failed");
    expect(daemon.failedSecretRequests.map((r) => [r.id, r.failure])).toEqual([["sr_1", "wrangler is not signed in."]]);
    expect(JSON.stringify(daemon.failedSecretRequests)).not.toContain(MARKER);
    daemon.dismissSecretRequest("sr_1");
  });
});

describe("AccountSecrets", () => {
  it("shows only set and the last 4, and replaces through a masked field", async () => {
    vi.spyOn(daemon, "accountSecrets").mockResolvedValue([{ name: "GLM_API_KEY", set: true, readable: true, last4: "4321", provider: "os_keychain" }]);
    const set = vi
      .spyOn(daemon, "setAccountSecret")
      .mockResolvedValue([{ name: "GLM_API_KEY", set: true, readable: true, last4: "7788", provider: "os_keychain" }]);
    render(AccountSecrets, { instanceId: "glm" });
    await screen.findByText("Set, ends in 4321");
    expect(document.querySelector('input[type="password"]')).toBeNull();
    await userEvent.click(screen.getByRole("button", { name: "Replace" }));
    const input = screen.getByLabelText("New value for GLM_API_KEY") as HTMLInputElement;
    expect(input.type).toBe("password");
    await userEvent.type(input, MARKER);
    await userEvent.click(screen.getByRole("button", { name: "Save" }));
    await screen.findByText("Set, ends in 7788");
    expect(set).toHaveBeenCalledWith("glm", "GLM_API_KEY", { value: MARKER });
    expect(document.body.textContent).not.toContain(MARKER);
    expect(document.querySelector('input[type="password"]')).toBeNull();
  });

  it("stays in step with the Environment list both ways", async () => {
    const list = vi
      .spyOn(daemon, "accountSecrets")
      .mockResolvedValueOnce([])
      .mockResolvedValue([{ name: "GLM_API_KEY", set: true, readable: true, last4: null, provider: "os_keychain" }]);
    vi.spyOn(daemon, "removeAccountSecret").mockResolvedValue([]);
    const onchange = vi.fn();
    const view = render(AccountSecrets, { instanceId: "glm", revision: "", onchange });
    await waitFor(() => expect(list).toHaveBeenCalledTimes(1));
    // A key added in the Environment list shows here.
    await view.rerender({ instanceId: "glm", revision: "GLM_API_KEY", onchange });
    await screen.findByText("Set");
    expect(list).toHaveBeenCalledTimes(2);
    // A key removed here tells the card, which reloads the Environment list.
    await userEvent.click(screen.getByRole("button", { name: "Remove" }));
    await waitFor(() => expect(onchange).toHaveBeenCalledTimes(1));
  });
});
