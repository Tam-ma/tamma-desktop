import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import PrPanel from "./PrPanel.svelte";

async function addComment(body: string) {
  await fireEvent.input(screen.getByLabelText("Comment file path"), { target: { value: "src/parser.ts" } });
  await fireEvent.input(screen.getByLabelText("Comment line"), { target: { value: "12" } });
  await fireEvent.input(screen.getByLabelText("Comment body"), { target: { value: body } });
  await fireEvent.click(screen.getByRole("button", { name: /Add comment on/ }));
}

async function setup(post: () => Promise<unknown>) {
  let head = "1234567";
  const request = vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    const { op } = args as { op: { op: string } };
    if (op.op === "pr_read") return { pr: { number: 8, title: "Parser", head_sha: head } };
    if (op.op === "pr_review") return post();
    return {};
  });
  render(PrPanel, { repo: "sample/parser", number: 8, stackId: "parser" });
  await screen.findByRole("button", { name: "Add comment on 1234567" });
  return { request, advanceHead() { head = "2345678"; } };
}
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("excludes stale comments, retains drafts on error and posts the confirmed revision on retry", async () => {
  const { request, advanceHead } = await setup(vi.fn().mockRejectedValueOnce(new Error("Unavailable")).mockResolvedValue({}));
  await addComment("Old revision only");
  advanceHead();
  await fireEvent.click(screen.getByRole("button", { name: "Refresh PR status" }));
  expect(screen.getByTestId("review-comment")).toHaveAttribute("data-stale");
  await addComment("Keep this check");
  await fireEvent.input(screen.getByLabelText("Review summary"), { target: { value: " Parser feedback " } });
  await fireEvent.click(screen.getByRole("checkbox"));
  const post = screen.getByRole("button", { name: "Post review" });
  await fireEvent.click(post);
  expect(screen.getByRole("alert")).toHaveTextContent("Unavailable");
  expect(screen.getAllByTestId("review-comment")).toHaveLength(2);
  await fireEvent.click(post);
  expect(request).toHaveBeenLastCalledWith("daemon_call", { op: { op: "pr_review", repo: "sample/parser",
    number: 8, commit_sha: "2345678", confirmed: true, body: "Parser feedback",
    comments: [{ path: "src/parser.ts", line: 12, body: "Keep this check" }] } });
  expect(screen.getByTestId("review-comment")).toHaveTextContent("Old revision only");
});

// BUG: the reply handler removes every currently postable draft, including comments added after submission.
it.fails("keeps a comment drafted while a previous review is posting", async () => {
  let sent!: () => void;
  const pending = new Promise<void>(resolve => { sent = resolve; });
  await setup(() => pending);
  await addComment("Already submitted");
  await fireEvent.click(screen.getByRole("checkbox"));
  await fireEvent.click(screen.getByRole("button", { name: "Post review" }));
  await addComment("Save for the next review");
  sent();
  await tick();
  await waitFor(() => expect(screen.getByRole("status")).toBeVisible());
  expect(screen.queryByTestId("review-comments")).toHaveTextContent("Save for the next review");
});
