import { cleanup, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import SubThreadView from "../dock/SubThreadView.svelte";
import OrcRow from "../canvas/OrcRow.svelte";
import DecisionCard from "../lawh/DecisionCard.svelte";
import ReviewThread from "../review/ReviewThread.svelte";

const issue = {id:"boundary", severity:"major", description:"Cover the boundary."};
const first = {kind:"plan", document_id:"review-1", subject_id:"plan-1", verdict:"request_changes", summary:"One test is missing.", issues:[issue], reviewers:[], responses:[{issueId:"boundary",response:"Added the boundary test."}], changes:[]};
const latest = {...first, document_id:"review-2", subject_id:"plan-2", verdict:"approve", summary:"Ready.", issues:[], responses:[], reviewers:[{provider:"codex", account:"Team account", verdict:"approve", summary:"Ready.", issues:[]}]};

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it.each(["dock", "conversation", "decision"])("shows the ordered review in the %s", async surface => {
  vi.spyOn(daemon,"call").mockResolvedValue({review_history:[first,latest]});
  if (surface === "dock") {
    render(SubThreadView,{props:{sub:{id:"w:plan:review:1", workflowId:"w", agent:"reviewer", title:"Review by Codex", projectId:"p", status:"done",lines:[{id:"l",who:"agent",text:'Done. {"verdict":"approve"}',at:0}]}}});
  } else if (surface === "conversation") {
    render(OrcRow,{props:{item:{kind:"review",id:"r",workflowId:"w",reviewKind:"plan",version:"v",at:0}}});
  } else {
    render(DecisionCard,{props:{decision:{id:"task-a", projectId:"p", workflowId:"w", documentType:"plan", documentId:"plan-2", documentBody:{summary:"Plan"},title:"Accept the plan",summary:"",url:"",status:"pending",at:0,severity:"normal",options:[],myVote:null,lockedOption:null}}});
  }
  const summary = await screen.findByText(/Review · Plan · Approve · 1 comment/);
  const details = summary.closest("details")!;
  expect(details.open).toBe(surface === "dock");
  if (!details.open) summary.click();
  expect(details).toHaveTextContent(/major · Cover the boundary.*Planner response.*Comment 1 · Added the boundary test.*Codex \(Team account\) · Approve/);
  expect(document.body.textContent).not.toContain('{"verdict"');
});

it("shows the accepted settlement while retaining the original reviewer findings", async () => {
  vi.spyOn(daemon, "call").mockResolvedValue({
    review_history: [{
      ...first,
      kind: "diff",
      settled: "accept",
      settled_reason: "The remaining improvement can follow separately.",
    }],
  });
  render(ReviewThread, { props: { workflowId: "w", kind: "diff", expanded: true } });
  const toggle = await screen.findByTestId("review-thread-toggle");
  expect(toggle).toHaveTextContent("Review · Changes · Accepted (settled) · 1 comment");
  const round = screen.getByRole("region", { name: "Review round 1" });
  expect(round).toHaveTextContent("This review was accepted through settlement.");
  expect(round).toHaveTextContent("The remaining improvement can follow separately.");
  expect(round).toHaveTextContent("Cover the boundary.");
});

it("keeps the review mounted across fresh snapshots and while the next version loads", async () => {
  let finish!: (value: unknown) => void;
  const pending = new Promise((resolve) => { finish = resolve; });
  const call = vi.spyOn(daemon, "call")
    .mockResolvedValueOnce({ review_history: [first] })
    .mockReturnValue(pending);
  const item = { kind: "review", id: "r", workflowId: "w", reviewKind: "plan", version: "v1", at: 0 } as const;
  const view = render(OrcRow, { props: { item } });
  const toggle = await screen.findByTestId("review-thread-toggle");
  const details = toggle.closest("details")!;
  const opened = new Promise((resolve) => details.addEventListener("toggle", resolve, { once: true }));
  toggle.click();
  await opened;

  // A new object with the same review must not trigger another read or collapse the row.
  await view.rerender({ item: { ...item } });
  expect(call).toHaveBeenCalledTimes(1);
  expect(toggle).toBeInTheDocument();

  await view.rerender({ item: { ...item, version: "v2" } });
  expect(call).toHaveBeenCalledTimes(2);
  expect(toggle).toBeInTheDocument();
  expect(details.open).toBe(true);
  finish({ review_history: [first, latest] });
  expect(await screen.findByText(/Review · Plan · Approve/)).toBe(toggle);
  expect(details.open).toBe(true);
});
