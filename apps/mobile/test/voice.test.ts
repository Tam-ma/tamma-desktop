import { describe, expect, it } from "vitest";

import { CLOUD_DICTATION_PRIVACY_COPY, VoicePolicyError, VoicePromptSession, type ComposerSubmit, type SpeechTranscriber, type VoicePrefs, type VoiceRecorder } from "../src/voice/voicePrompt";
import { demo } from "./support/app";

class FakeRecorder implements VoiceRecorder {
  recording = false;
  async start() {
    this.recording = true;
  }
  async stop() {
    this.recording = false;
    return new Uint8Array([1, 2, 3, 4]);
  }
}

const transcriber = (engine: "on-device" | "cloud", text = "pause wf-8f2 after the current gate"): SpeechTranscriber & { calls: number } => {
  const t = {
    engine,
    calls: 0,
    async transcribe() {
      t.calls += 1;
      return { text, confidence: 0.82 };
    },
  };
  return t;
};

function session(prefs: VoicePrefs = { cloudDictationOptIn: false, locale: "en-US" }, engine: "on-device" | "cloud" = "on-device") {
  const submitted: ComposerSubmit[] = [];
  const s = new VoicePromptSession("thread-retry", { recorder: new FakeRecorder(), transcriber: transcriber(engine), prefs: () => prefs, submit: async (p) => void submitted.push(p) });
  return { s, submitted };
}

describe("voice quick-prompt", () => {
  it("hold → release transcribes on-device and stops at review — never auto-sends", async () => {
    const { s, submitted } = session();
    await s.pressIn();
    expect(s.stage.stage).toBe("recording");
    const stage = await s.pressOut();
    expect(stage).toMatchObject({ stage: "reviewing", transcript: "pause wf-8f2 after the current gate" });
    expect(submitted).toEqual([]);
    expect(s.retainedAudio).toBeNull(); // audio dropped right after transcription
  });

  it("edit-before-send hands the edited text to the composer pipeline as a voice prompt", async () => {
    const { s, submitted } = session();
    await s.pressIn();
    await s.pressOut();
    s.edit("pause wf-8f2 after review, then draft release notes");
    await s.send("steer");
    expect(submitted).toEqual([{ threadId: "thread-retry", text: "pause wf-8f2 after review, then draft release notes", mode: "steer", source: "voice" }]);
    expect(s.stage.stage).toBe("handed-off");
  });

  it("refuses to send before review, or an empty prompt", async () => {
    const { s } = session();
    await expect(s.send("queue")).rejects.toBeInstanceOf(VoicePolicyError);
    await s.pressIn();
    await s.pressOut();
    s.edit("   ");
    await expect(s.send("queue")).rejects.toThrow(/empty/);
  });

  it("cloud dictation requires the explicit Settings opt-in", () => {
    expect(() => session({ cloudDictationOptIn: false, locale: "en-US" }, "cloud")).toThrow(/opt-in/);
    expect(() => session({ cloudDictationOptIn: true, locale: "en-US" }, "cloud")).not.toThrow();
    expect(CLOUD_DICTATION_PRIVACY_COPY).toMatch(/Off by default/);
  });

  it("a voice prompt lands in the durable queue with source=voice and is delivered to orc", async () => {
    const app = await demo();
    await app.model.start();
    const s = new VoicePromptSession("thread-retry", {
      recorder: new FakeRecorder(),
      transcriber: transcriber("on-device", "ship it after CI"),
      prefs: () => app.model.ui.get().voice,
      submit: async (p) => void (await app.model.orc.sendPrompt(p)),
    });
    await s.pressIn();
    await s.pressOut();
    await s.send("queue");
    const item = app.model.queue.list().at(-1)!;
    expect(item).toMatchObject({ kind: "orc.prompt", state: "acked", payload: { source: "voice", text: "ship it after CI" } });
  });
});
