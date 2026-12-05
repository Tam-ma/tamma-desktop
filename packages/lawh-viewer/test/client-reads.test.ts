import { expect, it } from "vitest";
import { LawhClient } from "../src/client.js";

it("uses the page coordinates to retrieve its decisions", async () => {
  const pages = new Map([["team/project/home", [{ decisionId: "d1", answerSeq: 4 }]]]);
  const client = new LawhClient(async (method, { workspace, project, page }) => {
    if (method !== "lawh.decisions") throw new Error("unknown method");
    return { decisions: pages.get([workspace, project, page].join("/")) };
  });
  expect(await client.decisions({ workspace: "team", project: "project", page: "home" })).toEqual([{ decisionId: "d1", answerSeq: 4 }]);
  expect(await client.decisions({ page: "unknown" })).toEqual([]);
});

it("attaches a reply to its parent and returns the identifier exposed by comments", async () => {
  const thread = {
    workspace: "team", page: "home", commentId: "thread",
    replies: [] as { body: unknown; commentId: string }[],
  };
  const client = new LawhClient(async (method, params) => {
    if (method === "lawh.comments") {
      const visible = thread.workspace === params["workspace"] && thread.page === params["page"];
      return { replies: visible ? thread.replies : [] };
    }
    if (method !== "lawh.comment_reply" || params["workspace"] !== thread.workspace || params["comment_id"] !== thread.commentId) {
      throw new Error("unknown thread");
    }
    const row = { body: params["body"], commentId: String(params["client_id"]) };
    thread.replies.push(row);
    return row;
  });
  const id = await client.reply("thread", "Follow up", "team");
  expect(id).toMatch(/^[0-9a-f]{32}$/);
  expect(await client.comments({ workspace: "team", page: "home" })).toEqual({ replies: [{ body: "Follow up", commentId: id }] });
  expect(await client.comments({ workspace: "other", page: "home" })).toEqual({ replies: [] });
});

it.each([null, "bad", 0])("maps a non-object response to a shape error", async (response) => {
  const client = new LawhClient(async () => response);
  await expect(client.decisions({ page: "home" })).rejects.toMatchObject({ code: "LAWH.CLIENT.SHAPE" });
});
