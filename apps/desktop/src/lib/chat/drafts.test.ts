// #976 A: drafts survive an app restart, bounded by the message floors; what does not fit is
// cut and said, never silently dropped. Today `ui.drafts` lives in memory only.
import { describe, expect, it, vi } from "vitest";
import { requestQuit } from "../shell/quit";
import { daemon } from "../stores/daemon.svelte";
import { UiStore, ui } from "../stores/ui.svelte";
import { DRAFTS_STORAGE_KEY, MAX_DRAFT_CHARS, boundDraft, loadDrafts, saveDrafts } from "./drafts";
import { MAX_PASTED_ATTACHMENTS, createPastedAttachment, type DraftAttachment } from "./pasted-attachments";

class MemoryStorage implements Storage {
  readonly items = new Map<string, string>();
  constructor(private readonly limit = Infinity) {}
  get length() { return this.items.size; }
  clear() { this.items.clear(); }
  getItem(key: string) { return this.items.get(key) ?? null; }
  key(i: number) { return [...this.items.keys()][i] ?? null; }
  removeItem(key: string) { this.items.delete(key); }
  setItem(key: string, value: string) {
    if (value.length > this.limit) throw new DOMException("full", "QuotaExceededError");
    this.items.set(key, value);
  }
}

/** The window closes: what was typed last is stored. */
const close = () => window.dispatchEvent(new Event("pagehide"));
const file = (content: string, existing: DraftAttachment[] = []) => createPastedAttachment(content, existing);

describe("composer drafts across a restart", () => {
  it("keeps each project's text and pasted files when the app starts again", () => {
    const storage = new MemoryStorage();
    const before = new UiStore(storage);
    before.setDraft("shop", "Rename the save button");
    before.addAttachment("shop", file("stack frame 1\n"));
    before.setDraft("blog", "Fix the RSS feed");
    close();

    const after = new UiStore(storage);
    expect(after.draftFor("shop")).toBe("Rename the save button");
    expect(after.attachmentsFor("shop").map((a) => a.content)).toEqual(["stack frame 1\n"]);
    expect(after.draftFor("blog")).toBe("Fix the RSS feed");
    expect(after.draftCutFor("shop")).toBe(false);
  });

  it("forgets a draft once it is cleared (its message is in the queue)", () => {
    const storage = new MemoryStorage();
    const ui = new UiStore(storage);
    ui.setDraft("shop", "hello");
    close();
    ui.setDraft("shop", "");
    close();
    expect(storage.getItem(DRAFTS_STORAGE_KEY)).toBeNull();
    expect(new UiStore(storage).draftFor("shop")).toBe("");
  });

  it("cuts a draft over the message limit and says so after the restart", () => {
    const storage = new MemoryStorage();
    const ui = new UiStore(storage);
    ui.setDraft("shop", "a".repeat(MAX_DRAFT_CHARS + 5));
    // Before the restart the box warns that the rest will not be kept.
    expect(ui.draftCutFor("shop")).toBe(true);
    close();
    const after = new UiStore(storage);
    expect(after.draftFor("shop")).toBe("a".repeat(MAX_DRAFT_CHARS));
    expect(after.draftCutFor("shop")).toBe(true);
    // Typing on clears the note for what was restored.
    after.setDraft("shop", "short");
    expect(after.draftCutFor("shop")).toBe(false);
  });

  it("keeps only the files within the attachment caps", () => {
    const files: DraftAttachment[] = [];
    for (let i = 0; i <= MAX_PASTED_ATTACHMENTS; i++) files.push(file(`file ${i}\n`, files));
    const bounded = boundDraft("", files);
    expect(bounded.attachments).toHaveLength(MAX_PASTED_ATTACHMENTS);
    expect(bounded.cut).toBe(true);
    const big = file("x".repeat(256 * 1024 + 1));
    expect(boundDraft("t", [big])).toEqual({ text: "t", attachments: [], cut: true });
  });

  it("keeps the text alone when storage is full", () => {
    const storage = new MemoryStorage(2_000);
    const ui = new UiStore(storage);
    ui.setDraft("shop", "Keep this text");
    ui.addAttachment("shop", file("y".repeat(5_000)));
    close();
    const after = new UiStore(storage);
    expect(after.draftFor("shop")).toBe("Keep this text");
    expect(after.attachmentsFor("shop")).toEqual([]);
    expect(after.draftCutFor("shop")).toBe(true);
  });

  it("says so when storage is too full for a draft that is only a file", () => {
    const storage = new MemoryStorage(2_000);
    const ui = new UiStore(storage);
    ui.addAttachment("shop", file("y".repeat(5_000)));
    close();
    // While the app is open the box warns; after a restart it says what was not kept.
    expect(ui.draftCutFor("shop")).toBe(true);
    const after = new UiStore(storage);
    expect(after.attachmentsFor("shop")).toEqual([]);
    expect(after.draftCutFor("shop")).toBe(true);
    after.setDraft("shop", "");
    close();
    expect(new UiStore(storage).draftCutFor("shop")).toBe(false);
  });

  it("stores a draft after a pause in typing, and never rewrites its files for a keystroke", () => {
    vi.useFakeTimers();
    try {
      const storage = new MemoryStorage();
      const writes: string[] = [];
      const setItem = storage.setItem.bind(storage);
      storage.setItem = (key, value) => { writes.push(value); setItem(key, value); };
      const ui = new UiStore(storage);
      ui.addAttachment("shop", file("a big log\n"));
      vi.advanceTimersByTime(2_000);
      expect(writes.filter((w) => w.includes("a big log"))).toHaveLength(1);
      writes.length = 0;
      for (let i = 1; i <= 20; i++) {
        ui.setDraft("shop", "x".repeat(i));
        vi.advanceTimersByTime(50);
      }
      expect(writes).toEqual([]);
      vi.advanceTimersByTime(2_000);
      expect(writes).toHaveLength(1);
      expect(writes[0]).not.toContain("a big log");
      const after = new UiStore(storage);
      expect(after.draftFor("shop")).toBe("x".repeat(20));
      expect(after.attachmentsFor("shop").map((a) => a.content)).toEqual(["a big log\n"]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("stores a draft before the app quits", async () => {
    vi.spyOn(daemon, "request").mockResolvedValue({});
    ui.setDraft("quit-test", "Typed a moment ago");
    await requestQuit("quit");
    expect(new UiStore(localStorage).draftFor("quit-test")).toBe("Typed a moment ago");
    ui.setDraft("quit-test", "");
    vi.restoreAllMocks();
  });

  it("ignores what it cannot read and never throws without storage", () => {
    const storage = new MemoryStorage();
    storage.setItem(DRAFTS_STORAGE_KEY, "{not json");
    expect(loadDrafts(storage)).toEqual({});
    storage.setItem(DRAFTS_STORAGE_KEY, JSON.stringify({ shop: { text: 5, attachments: [{ id: 1 }] }, blog: "x", news: { text: "hi" } }));
    expect(loadDrafts(storage)).toEqual({ news: { text: "hi", attachments: [], cut: false } });
    storage.setItem(DRAFTS_STORAGE_KEY, JSON.stringify(["x"]));
    expect(loadDrafts(storage)).toEqual({});
    expect(loadDrafts(null)).toEqual({});
    expect(() => saveDrafts(null, { shop: { text: "x", attachments: [], cut: false } }, true)).not.toThrow();
    const broken = new MemoryStorage(0);
    expect(() => saveDrafts(broken, { shop: { text: "x", attachments: [], cut: false } }, true)).not.toThrow();
  });
});
