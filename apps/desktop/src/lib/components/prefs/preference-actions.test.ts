import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it } from "vitest";
import { announcer, Announcer } from "../../a11y/announcer.svelte";
import { i18n, I18nStore } from "../../i18n/i18n.svelte";
import { UiStore, ui } from "../../stores/ui.svelte";
import PreferencesView from "./PreferencesView.svelte";

afterEach(() => {
  cleanup();
  ui.setTheme("system");
  i18n.setLocale("en");
  i18n.setExperimental([]);
  announcer.reset();
  announcer.setVerbosity("standard");
  localStorage.clear();
});

it("applies each appearance choice to the document and restores it on the next launch", async () => {
  render(PreferencesView, { page: "theme" });
  for (const theme of ["dark", "light", "high-contrast", "system"] as const) {
    const choice = screen.getByTestId(`prefs-theme-${theme}`);
    await fireEvent.click(choice);
    expect(choice).toHaveAttribute("aria-checked", "true");
    expect(document.documentElement.dataset["theme"]).toBe(theme === "system" ? undefined : theme);
    const nextLaunch = new UiStore(localStorage);
    nextLaunch.load();
    expect(nextLaunch.theme).toBe(theme);
  }
});

it("changes the document language and direction and reloads the saved locale", async () => {
  i18n.setExperimental(["arabic"]);
  render(PreferencesView, { page: "theme" });
  for (const [locale, dir] of [["ar", "rtl"], ["en", "ltr"]] as const) {
    const choice = screen.getByTestId(`locale-${locale}`);
    await fireEvent.click(choice);
    expect(choice).toHaveAttribute("aria-checked", "true");
    expect(document.documentElement).toHaveAttribute("dir", dir);
    expect(document.documentElement).toHaveAttribute("lang", locale);
    expect(new I18nStore(localStorage, ["arabic"]).locale).toBe(locale);
  }
});

it("speaks a sample at the preview level while keeping the selected verbosity for real announcements", async () => {
  render(PreferencesView, { page: "notifications" });
  await fireEvent.click(screen.getByTestId("verbosity-quiet"));
  await fireEvent.change(screen.getByTestId("prefs-preview-level"), { target: { value: "verbose" } });
  await fireEvent.click(screen.getByTestId("verbosity-fire"));
  expect(announcer.assertive).toBe("Decision pending: Approve CSP change. Open the Reading Room to answer.");
  expect(new Announcer(undefined, localStorage).verbosity).toBe("quiet");
  expect(announcer.announce("decision", { title: "Approve edits" })).toBe("Decision: Approve edits");
});
