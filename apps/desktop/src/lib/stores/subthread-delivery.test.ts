import { expect, it, vi } from "vitest";
import type { SubThread } from "../ipc/types";
import { i18n } from "../i18n/i18n.svelte";
import { DaemonStore } from "./daemon.svelte";
import { ensureProject } from "./projection";

const sub: SubThread = { id: "copy", projectId: "docs", title: "Copy edit", agent: "writer", status: "running", lines: [] };

it("resolves an agent-message title from the most specific available source", () => {
  const daemon = new DaemonStore();
  ensureProject(daemon.state, "docs", "Documentation");
  daemon.state.subThreads = [sub];
  daemon.state.threadTitles["remembered"] = "Earlier discussion";
  expect(daemon.threadTitle("remembered", " Supplied title ")).toBe("Supplied title");
  expect(daemon.threadTitle("remembered", " ")).toBe("Earlier discussion");
  expect(daemon.threadTitle("docs")).toBe("Documentation");
  expect(daemon.threadTitle("copy")).toBe("Copy edit");
  daemon.state.subThreads[0]!.title = "";
  expect(daemon.threadTitle("copy")).toBe("@writer");
  expect(daemon.threadTitle("archived")).toBe("archived");
  expect(daemon.threadTitle(null)).toBe("another thread");
});

it.each([
  { stage: true, reply: { message_id: "accepted", delivered: true }, label: "chat.delivered" },
  { stage: true, reply: {}, label: "chat.pending" },
  { stage: false, reply: { message_id: "scheduled", delivery: "mid_turn" }, label: "chat.pending" },
  { stage: false, reply: { message_id: "queued" }, label: "chat.queued" },
  { stage: false, reply: { message_id: "accepted", delivered: true }, label: "chat.delivered" },
] as const)("mirrors the accepted instruction and gives its delivery state ($stage, $label)", async ({ stage, reply, label }) => {
  const daemon = new DaemonStore();
  daemon.lastSteerIds[sub.id] = "previous";
  let mirrored: unknown;
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if (!("op" in args)) throw new Error("Unexpected request");
    const op = args.op;
    if (op.op === "provider_turn_list") return { turns: [
      { turn_id: "wrong", status: "running", project_id: "other", sub_thread_id: sub.id },
      { turn_id: "right", status: "running", project_id: "docs", sub_thread_id: sub.id },
    ] };
    if (op.op === "provider_turn_steer" && op.turn_id === "right" && op.input === "Edit heading") return reply;
    if (op.op === "thread_send" && op.thread_id === sub.id && op.text === "Edit heading") return reply;
    if (op.op === "orc_steer_mirror") { mirrored = op; return {}; }
    throw new Error("Wrong delivery target");
  });
  const result = await daemon.steerSubThread({ ...sub, workflowStage: stage }, "Edit heading");
  expect(result).toBe(i18n.t(label));
  const source = "message_id" in reply ? reply.message_id : undefined;
  expect(daemon.lastSteerIds[sub.id]).toBe(source);
  expect(mirrored).toEqual({
    op: "orc_steer_mirror", project_id: "docs", sub_thread_id: "copy", text: "Edit heading",
    ...(source ? { source_message_id: source } : {}),
  });
});

it.each([true, false])("keeps the prior receipt when no stage or ordinary message is accepted (%s)", async stage => {
  const daemon = new DaemonStore();
  daemon.lastSteerIds[sub.id] = "previous";
  const requests = vi.spyOn(daemon, "request").mockResolvedValue({});
  await expect(daemon.steerSubThread({ ...sub, workflowStage: stage }, "Update")).rejects.toThrow(i18n.t(stage ? "chat.inactive" : "chat.uncertain"));
  expect(daemon.lastSteerIds[sub.id]).toBe("previous");
  expect(requests).toHaveBeenCalledTimes(1);
});

it("retains the delivery receipt and identifies a separate mirror failure", async () => {
  const daemon = new DaemonStore();
  vi.spyOn(daemon, "request").mockResolvedValueOnce({ message_id: "reply", delivered: true }).mockRejectedValueOnce("Mirror offline");
  expect(await daemon.steerSubThread(sub, "Update")).toBe(i18n.t("chat.delivered") + " " + i18n.t("chat.unmirrored"));
  expect(daemon.lastSteerIds[sub.id]).toBe("reply");
});
