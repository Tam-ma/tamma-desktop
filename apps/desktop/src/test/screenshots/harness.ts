/**
 * Screenshot harness entry (development only, see index.html). Uses the test
 * fixtures, so it must stay under `src/test/` and out of the product bundle.
 */
import { mount } from "svelte";
// Load the add-project target before the App graph: the dev server evaluates modules in import
// order, and the App imports reach `new-project.svelte.ts` (which reads `THIS_COMPUTER` at
// construction) before this module would otherwise have run.
import "../../lib/shell/new-project.svelte";
import App from "../../App.svelte";
import "../../app.css";
import { i18n } from "../../lib/i18n/i18n.svelte";
import { SETTINGS_SECTIONS } from "../../lib/settings/pages";
import { daemon } from "../../lib/stores/daemon.svelte";
import type { ChromePlatform, WindowController } from "../../lib/shell/window-chrome.svelte";
import { ui, type SettingsSection, type ThemePref } from "../../lib/stores/ui.svelte";
import { DemoTransport } from "../fixtures/demo-transport";

const query = new URLSearchParams(location.search);
const scene = query.get("scene") ?? "thread";
const theme = (query.get("theme") ?? "dark") as ThemePref;

localStorage.clear();
ui.load();
ui.setTheme(theme);
if (query.get("lang") === "ar") i18n.setLocale("ar");

const target = document.getElementById("app");
if (!target) throw new Error("#app mount point missing");
/** Stand-in window so the title bar can be drawn for each platform in a browser. */
function previewWindow(platform: ChromePlatform): WindowController {
  let maximized = query.get("maximized") === "true";
  return {
    platform,
    minimize: async () => {},
    toggleMaximize: async () => {
      maximized = !maximized;
    },
    close: async () => {},
    isMaximized: async () => maximized,
    isFullscreen: async () => false,
  };
}

const chrome = query.get("chrome") as ChromePlatform | null;
mount(App, {
  target,
  props: { transport: new DemoTransport({ replyDelayMs: 0 }), ...(chrome ? { chrome: previewWindow(chrome) } : {}) },
});

function applyScene(): void {
  if (scene.startsWith("settings-")) {
    // settings-<section> or settings-<section>-<page>, e.g. settings-ai-accounts-fallback.
    // Older scene names (settings-providers-fallback) go through the legacy section ids.
    const rest = scene.slice("settings-".length);
    const section = SETTINGS_SECTIONS.find((s) => rest === s.id || rest.startsWith(`${s.id}-`));
    if (section) ui.showSettings(section.id, rest.slice(section.id.length + 1) || undefined);
    else {
      const [legacy, ...page] = rest.split("-");
      ui.showSettings(legacy as SettingsSection, page.join("-") || undefined);
    }
  }
  else if (scene === "palette") ui.paletteOpen = true;
  else if (scene === "usage") ui.openUsage("limits");
  else if (scene === "welcome") ui.openView("welcome");
  else if (scene === "inbox") ui.openView("inbox");
  else if (scene === "quit") ui.quitCount = 3;
  else if (scene === "right") ui.openRight("lawh");
  else if (scene === "empty" && daemon.scratch) daemon.selectProject(daemon.scratch.id);
  else if (scene === "zen") ui.toggleZen();
}

// Let the fixture stream land before switching scene, then signal readiness.
setTimeout(() => {
  applyScene();
  setTimeout(() => document.body.setAttribute("data-ready", "true"), 350);
}, 350);
