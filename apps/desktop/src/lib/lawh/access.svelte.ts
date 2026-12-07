/**
 * Lawh is only for people signed in with a Tamma account.
 *
 * Signed out: there is no Lawh at all. The Decisions tab is hidden and never navigated to,
 * and decisions are answered inline as cards in the chat (`task.respond`, so workflow gates
 * still resume). Signed in: decisions publish to hosted Lawh, can be answered in the app or
 * on the web, and changes made offline wait in the local queue.
 *
 * This holder has no imports so the UI store can read it without an import cycle; the Tamma AI
 * store (`brain.svelte.ts`) keeps it current from `brain.status`.
 */
class LawhAccess {
  /** A Tamma account is signed in (false until the first status read says otherwise). */
  signedIn = $state(false);
}

export const lawhAccess = new LawhAccess();
