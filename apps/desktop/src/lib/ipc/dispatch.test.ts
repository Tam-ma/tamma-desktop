import { expect, expectTypeOf, it } from "vitest";
import { selectTransport } from "./select";
import { isShellCommand, DAEMON_COMMANDS, SHELL_COMMANDS, type CommandName } from "./types";

// A command added to CommandMap must be assigned to one of the two dispatch paths.
type ClassifiedCommand = (typeof SHELL_COMMANDS)[number] | (typeof DAEMON_COMMANDS)[number];
expectTypeOf<ClassifiedCommand>().toEqualTypeOf<CommandName>();

it.each(SHELL_COMMANDS)("classifies %s for the shell", (name) => {
  expect(isShellCommand(name)).toBe(true);
});

it.each(DAEMON_COMMANDS)("classifies %s for the daemon", (name) => {
  expect(isShellCommand(name)).toBe(false);
});

it("selects a disconnected transport in a browser and propagates a readable command refusal", async () => {
  const transport = selectTransport();
  expect(await transport.connect()).toMatchObject({ native: false, handshake: { outcome: "rejected" } });
  await expect(transport.request("task_focus", { taskId: "task", projectId: "project" })).rejects.toMatchObject({ code: "DAEMON.NOT_CONNECTED" });
});
