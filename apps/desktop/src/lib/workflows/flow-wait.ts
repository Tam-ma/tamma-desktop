import type { MessageKey } from "../i18n/catalog.en";
import type { WorkflowRunState } from "../ipc/types";

/**
 * The line a run waiting for the flow store (`gate: "flow_off"`) shows, after why it waits: the
 * store can't be read, its address or client can't be used, its switch for the flow is not a
 * boolean (never said to be switched off), or a reason this app does not know (neutral). Only a
 * flow the store turned off reads as switched off, after the run the work waits to start.
 */
export function flowWaitKey(wait: NonNullable<WorkflowRunState["waitingForFlow"]>): MessageKey {
  const debug = wait.run === "debug";
  switch (wait.store) {
    case "unreadable":
      return "run.flowOff.unreadable";
    case "address":
      return "run.flowOff.address";
    case "client":
      return "run.flowOff.client";
    case "switch":
      return debug ? "run.flowOff.switchDebug" : "run.flowOff.switchCoding";
    case "other":
      return "run.flowOff.other";
    default:
      return debug ? "run.flowOff.debug" : "run.flowOff.coding";
  }
}
