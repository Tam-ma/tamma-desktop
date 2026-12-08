/**
 * Lawh is only for people signed in with a Tamma account who turned it on.
 *
 * Signed out, or signed in with "Decisions on the web" off (the default): there is no Lawh at
 * all. The Decisions tab is hidden and never navigated to, and decisions are answered inline as
 * cards in the chat (`task.respond`, so workflow gates still resume); nothing is uploaded.
 * Turned on (Settings → Tamma AI): decisions publish to hosted Lawh, can be answered in the app
 * or on the web, and changes made offline wait in the local queue.
 *
 * This holder has no imports so the UI store can read it without an import cycle; the Tamma AI
 * store (`brain.svelte.ts`) keeps it current from `brain.status`.
 */
class LawhAccess {
  /** A Tamma account is signed in (false until the first status read says otherwise). */
  signedIn = $state(false);
  /** Which account (compared only, to notice an account switch); null when signed out. */
  account = $state<string | null>(null);
  /** The account turned "Decisions on the web" on (`optedIn` from tammad; default off). */
  enabled = $state(false);

  /** Lawh is in use: signed in and turned on. Everything that shows or calls Lawh checks this. */
  get on(): boolean {
    return this.signedIn && this.enabled;
  }
}

export const lawhAccess = new LawhAccess();
