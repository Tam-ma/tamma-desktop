import { tick } from "svelte";
import { ui } from "../stores/ui.svelte";
import { approvalRowId } from "../workflows/chat-cards";

/** One pending approval's card, as the main chat marks it. */
export function approvalAnchor(approval: { turnId: string; requestId: string }): string {
  return `${approval.turnId}/${approval.requestId}`;
}

/**
 * The main chat's card for `approval`, a row of the thread where the person answers an agent's
 * ask. `null` when the main chat is not showing it (another view, or the row is scrolled far
 * enough away that the virtualized thread has not mounted it).
 */
export function findChatApprovalCard(root: ParentNode, approval: { turnId: string; requestId: string }): HTMLElement | null {
  const anchor = approvalAnchor(approval);
  for (const el of root.querySelectorAll<HTMLElement>("[data-chat-thread] [data-approval-anchor]")) {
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

const nextFrame = () =>
  new Promise<void>((resolve) => (typeof requestAnimationFrame === "function" ? requestAnimationFrame(() => resolve()) : setTimeout(resolve, 0)));

/**
 * The dock's link to the main chat's card. The card is not on screen when another view is open,
 * the dock fills the canvas, or its row is scrolled out of the thread: switch to the chat,
 * restore the dock and scroll the thread to the card's row first, then open the card.
 */
export async function showChatApprovalCard(approval: { turnId: string; requestId: string }): Promise<boolean> {
  if (openChatApprovalCard(document, approval)) return true;
  if (ui.view !== "orc") ui.openView("orc");
  if (ui.dockMode === "maximized") ui.setDockMode("open");
  await tick();
  if (openChatApprovalCard(document, approval)) return true;
  const rowId = approvalRowId(approval);
  ui.jumpTarget = rowId;
  for (let frame = 0; frame < 6; frame += 1) {
    await tick();
    if (openChatApprovalCard(document, approval)) return true;
    await nextFrame();
  }
  if (openChatApprovalCard(document, approval)) return true;
  // No such row (the ask was answered meanwhile): leave no jump behind for a later render.
  if (ui.jumpTarget === rowId) ui.jumpTarget = null;
  return false;
}
