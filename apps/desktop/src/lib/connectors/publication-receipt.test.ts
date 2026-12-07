import { expect, it } from "vitest";
import { flowReduce, INITIAL_FLOW, receiptFromLawh, receiptFromLinear } from "./model";

it.each([
  receiptFromLinear({ status: "published", publication: { publication_id: "item-1" } }, 17),
  receiptFromLawh({ page: "page-1", version: 3, url: "https://example.test/page" }, 17),
])("shows the $destination receipt only after a confirmed publication", (receipt) => {
  let flow = flowReduce(INITIAL_FLOW, { type: "select", documentId: "doc" });
  flow = flowReduce(flow, { type: "destination", destination: receipt.destination });
  expect(flowReduce(flow, { type: "receipt", receipt }).receipt).toBeNull();
  flow = flowReduce(flow, { type: "confirm", confirmed: true });
  flow = flowReduce(flow, { type: "publish" });
  flow = flowReduce(flow, { type: "receipt", receipt });
  expect(flow.step).toBe("receipt");
  expect(flow.receipt).toEqual(receipt.destination === "linear"
    ? { destination: "linear", reference: "item-1", status: "published", url: null, at: 17 }
    : { destination: "reading_room", reference: "page-1", status: "v3", url: "https://example.test/page", at: 17 });
});

it("handles an absent Linear publication without inventing a successful reference", () => {
  expect(receiptFromLinear(null, 2)).toMatchObject({ reference: "", status: "unknown", url: null });
});
