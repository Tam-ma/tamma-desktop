/** The app-wide automation tutorial (see `tutorial/tutorial.svelte.ts`). */
import { AutomationTutorial } from "../tutorial/tutorial.svelte";
import { daemon } from "./daemon.svelte";
import { ui } from "./ui.svelte";

export const tutorial = new AutomationTutorial(daemon, ui);
