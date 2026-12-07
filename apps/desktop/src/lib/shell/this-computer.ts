/**
 * The id of the Add project target for this computer. A leaf module: `new-project.svelte.ts`
 * reads it while it initialises, and importing it from `add-project-target.svelte.ts` (which
 * reaches `new-project` back through the stores) left it uninitialised at that moment.
 */
export const THIS_COMPUTER = "this-computer";
