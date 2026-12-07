import * as svelte from "svelte";
import { expect, it, vi } from "vitest";
import "../../App.svelte";
import { ui } from "../../lib/stores/ui.svelte";

it("marks the requested settings scene ready after the fixture and window controls render", async () => {
  const locationBefore = location.href;
  const root = document.createElement("div");
  root.id = "app";
  document.body.appendChild(root);
  history.replaceState({}, "", "?scene=settings-appearance-theme&theme=light&chrome=windows&maximized=true");
  const mount = vi.spyOn(svelte, "mount");
  vi.useFakeTimers();
  try {
    await import("./harness");
    await vi.advanceTimersByTimeAsync(350);
    expect(ui.settingsPage).toBe("theme");
    expect(root.querySelector('[data-testid="settings-content"]')).toHaveAttribute("data-section", "appearance");
    expect(root.querySelector('[data-testid="window-maximize"]')).toHaveAttribute("data-maximized", "true");
    expect(document.body).not.toHaveAttribute("data-ready");
    await vi.advanceTimersByTimeAsync(350);
    expect(document.body).toHaveAttribute("data-ready", "true");
  } finally {
    const app = mount.mock.results[0]?.value;
    if (app) await svelte.unmount(app);
    vi.useRealTimers();
    root.remove();
    document.body.removeAttribute("data-ready");
    history.replaceState({}, "", locationBefore);
    localStorage.clear();
  }
});
