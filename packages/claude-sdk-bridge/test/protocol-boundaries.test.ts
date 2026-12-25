import { expect, it } from "vitest";
import { MAX_LINE_BYTES, parseInbound, MAX_ALLOWED_TOOLS } from "../src/protocol.js";

it("accepts a line exactly at the inbound byte budget", () => {
  const overhead = JSON.stringify({ type: "user", text: "" }).length;
  const line = JSON.stringify({ type: "user", text: "x".repeat(MAX_LINE_BYTES - overhead) });
  expect(parseInbound(line).type).toBe("user");
  expect(() => parseInbound(line + " ")).toThrow("frame too large");
});

it("enforces the inbound byte budget on multibyte steering text", () => {
  const line = JSON.stringify({ type: "user", text: "é".repeat(MAX_LINE_BYTES / 2) });
  expect(() => parseInbound(line)).toThrow("frame too large");
});

it.each([
  [{ requireToolApproval: false }, "requireToolApproval"],
  [{ ownSettingsOnly: false }, "ownSettingsOnly"],
  [{ settings: { permissions: {} } }, "settings"],
  [{ includePartialMessages: "true" }, "booleans"],
  [{ forkSession: 1 }, "booleans"],
  [{ mcpServers: [] }, "must be an object"],
  [{ mcpServers: { local: null } }, "must be an object"],
  [{ mcpServers: { local: { command: "tool", args: [1] } } }, "args must be strings"],
  [{ mcpServers: { local: { command: "tool", timeout: "1" } } }, "timeout must be a positive integer"],
  [{ allowedTools: Array.from({ length: MAX_ALLOWED_TOOLS + 1 }, (_, i) => "tool" + i) }, "allowedTools"],
] as const)("rejects invalid start options %j", (options, reason) => {
  const frame = JSON.stringify({ type: "start", protocol: 2, model: "scripted", prompt: "", ...options });
  expect(() => parseInbound(frame)).toThrow(reason);
});
