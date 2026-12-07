import { expect, it } from "vitest";
import { b64url, ctEqual, frame, fromB64url, fromHex, hmacKey, toHex } from "../src/crypto.js";
import { CLOSED, onKey, pan } from "../src/lightbox.js";
import { parseRequest, preserveRootAttributes, ContentBridge } from "../src/bridge.js";
import { LawhClient } from "../src/client.js";
import { applyFrameAttributes, frameAttributes } from "../src/sandbox.js";
import { signVersionUrl, verifyVersionUrl } from "../src/signed-url.js";

it.each(["", "a", "ab", "abc", "é🌙"])("encodes %j as unpadded base64url and recovers its original bytes", input => {
  const bytes = new TextEncoder().encode(input);
  const encoded = Buffer.from(input).toString("base64url");
  expect(b64url(bytes)).toBe(encoded);
  expect(fromB64url(encoded)).toEqual(bytes);
});

it("rejects invalid byte representations and short signing keys", async () => {
  for (const value of ["?", "a"]) expect(fromB64url(value)).toBeNull();
  for (const hex of ["a", "xf"]) expect(fromHex(hex)).toBeNull();
  expect(ctEqual(new Uint8Array(1), new Uint8Array())).toBe(false);
  await expect(hmacKey(new Uint8Array(31))).rejects.toThrow(RangeError);
  expect(toHex(frame([new Uint8Array([255])]))).toBe("0000000000000001ff");
});

it("refuses invalid coordinates both when signing and reading", async () => {
  const key = await hmacKey(new Uint8Array(32));
  const coords = { tenantId: "tenant", projectId: "project", pageId: "home", version: 0 };
  const options = { now: 10, ttlMs: 100, keyEpoch: 1, audience: "reader", grantGeneration: 1 };
  await expect(signVersionUrl(key, coords, options)).rejects.toThrow("invalid version coordinates");
  expect(await verifyVersionUrl(coords, "", { ...options, keyFor: async () => key })).toBe(false);
});

it("preserves spaced attributes and rejects a missing sandbox after navigation", () => {
  expect(preserveRootAttributes("<html class = 'report' DATA-LAWH-MODE = dark>", "light", "ar"))
    .toBe('<html class = \'report\' data-lawh-mode="light" data-lawh-lang="ar">');
  expect(() => preserveRootAttributes("", "light", "fr" as never)).toThrow(RangeError);
  const attrs = frameAttributes("https://content.example/file", "https://content.example", "page");
  expect(() => applyFrameAttributes({ setAttribute() {}, getAttribute: () => null }, attrs)).toThrow(RangeError);
});

it("returns the same closed lightbox after pan and ignores navigation with no items", () => {
  expect(pan(CLOSED, 1, 1, "ltr")).toBe(CLOSED);
  expect(onKey(CLOSED, "ArrowRight", 3, "rtl").state).toBe(CLOSED);
  const state = { ...CLOSED, open: true };
  expect(onKey(state, "ArrowLeft", 0, "ltr").state).toBe(state);
});

it("rejects malformed outline entries and empty messages", () => {
  expect(parseRequest({ type: "outline", entries: [null] })).toBeNull();
  const source = {};
  const bridge = new ContentBridge({ frameWindow: source, now: () => 0, lastActivation: () => null, post() {}, onRequest() {} });
  expect(bridge.handle({ source, origin: "null", data: undefined })).toEqual({ ok: false, reason: "SHAPE" });
});

it("maps untyped transport failures and returns empty ids when a transport omits them", async () => {
  const client = new LawhClient(async (method, params) => {
    if (method === "lawh.decision_answer") return { workspace: params["workspace"] };
    if (method === "lawh.comments") throw new Error("disconnected");
    return {};
  });
  expect(await client.answer({ decisionId: "d", answerSeq: 0, revision: 1 }, "yes", undefined, "team")).toEqual({ workspace: "team" });
  await expect(client.comments({ page: "home" })).rejects.toMatchObject({ code: "LAWH.CLIENT.TRANSPORT" });
  expect(await client.post({ page: "home" }, "new")).toBe("");
  expect(await client.reply("parent", "reply")).toBe("");
});

it("keeps boolean attributes and replaces an unterminated appearance attribute", () => {
  expect(preserveRootAttributes("<html hidden data-lawh-mode='old>", "dark", "en"))
    .toBe('<html hidden data-lawh-mode="dark" data-lawh-lang="en">');
});
