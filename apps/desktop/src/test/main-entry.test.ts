import { tick, unmount } from "svelte";
import { expect, it, vi } from "vitest";
import "../App.svelte";

it("mounts the desktop shell into the document's app root", async () => {
  const target = document.createElement("div");
  target.id = "app";
  document.body.appendChild(target);
  try {
    const { default: app } = await import("../main");
    try {
      await tick();
      expect(target.querySelector('[data-testid="welcome"]')).toBeInTheDocument();
    } finally {
      await unmount(app);
    }
  } finally {
    target.remove();
  }
});

it("reports a missing app root at startup", async () => {
  vi.resetModules();
  await expect(import("../main")).rejects.toThrow("#app mount point missing");
}, 30000);
