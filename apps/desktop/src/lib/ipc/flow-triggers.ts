/**
 * The shared-flow triggers Desktop fires. Every call site uses these names, and
 * `flow-triggers.test.ts` compares them with the engine's list (`flow-catalog.v1.json`).
 */
export const FLOW_TRIGGER = {
  projectOpened: "project-opened",
  personRequest: "person-request",
} as const;

export type FlowTrigger = (typeof FLOW_TRIGGER)[keyof typeof FLOW_TRIGGER];
