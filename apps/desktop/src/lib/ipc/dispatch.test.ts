import { expect, expectTypeOf, it } from "vitest";
import { selectTransport } from "./select";
import type { DAEMON_COMMANDS, SHELL_COMMANDS, CommandName } from "./types";

// A command added to CommandMap must be assigned to one of the two dispatch paths.
type ClassifiedCommand = (typeof SHELL_COMMANDS)[number] | (typeof DAEMON_COMMANDS)[number];
expectTypeOf<ClassifiedCommand>().toEqualTypeOf<CommandName>();

it("selects a disconnected transport in a browser and propagates a readable command refusal", async () => {
  const transport = selectTransport();
  expect(await transport.connect()).toMatchObject({ native: false, handshake: { outcome: "rejected" } });
  await expect(transport.request("task_focus", { taskId: "task", projectId: "project" })).rejects.toMatchObject({ code: "DAEMON.NOT_CONNECTED" });
});
