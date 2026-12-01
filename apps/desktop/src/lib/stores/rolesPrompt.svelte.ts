/** The app-wide first-run question about roles (see `settings/rolesPrompt.svelte.ts`). */
import { RolesPrompt } from "../settings/rolesPrompt.svelte";
import { daemon } from "./daemon.svelte";
import { ui } from "./ui.svelte";

export const rolesPrompt = new RolesPrompt(daemon, ui);
