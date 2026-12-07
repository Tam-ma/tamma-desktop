import { expect, it } from "vitest";
import { FakeSocket, harness } from "./harness/runtime.js";

it.each([[1005, 1000], [1001, 1001]])("answers ping only and acknowledges close %i as %i", (code, expected) => {
  const live = harness().lives.instance("project");
  const socket = new FakeSocket();
  live.webSocketMessage(socket, "ping");
  live.webSocketMessage(socket, "other");
  live.webSocketMessage(socket, new ArrayBuffer(4));
  expect(socket.received).toEqual(["pong"]);
  live.webSocketClose(socket, code);
  expect(socket.closed).toEqual({ code: expected, reason: "closed" });
});
