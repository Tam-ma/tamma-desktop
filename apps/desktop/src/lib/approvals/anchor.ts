/** One pending approval's card, as the main chat's approval strip marks it. */
export function approvalAnchor(approval: { turnId: string; requestId: string }): string {
  return `${approval.turnId}/${approval.requestId}`;
}

/**
 * The main chat's card for `approval`, where the person answers an agent's ask. `null` when
 * the main chat is not showing it.
 */
export function findChatApprovalCard(root: ParentNode, approval: { turnId: string; requestId: string }): HTMLElement | null {
  const anchor = approvalAnchor(approval);
  for (const el of root.querySelectorAll<HTMLElement>("[data-chat-approvals] [data-approval-anchor]")) {
    if (el.dataset["approvalAnchor"] === anchor) return el;
  }
  return null;
}

/** Brings the main chat's card for `approval` into view and focuses it. */
export function openChatApprovalCard(root: ParentNode, approval: { turnId: string; requestId: string }): boolean {
  const card = findChatApprovalCard(root, approval);
  if (!card) return false;
  card.scrollIntoView({ block: "nearest", behavior: "smooth" });
  if (!card.hasAttribute("tabindex")) card.setAttribute("tabindex", "-1");
  card.focus({ preventScroll: true });
  return true;
}
