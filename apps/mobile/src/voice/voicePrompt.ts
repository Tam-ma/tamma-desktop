/**
 * Voice Quick-Prompt → orc prompt adapter (UX §5.1, D7-5 D4).
 *
 * Voice is a prompt *source*, not a feature fork: hold to talk → on-device
 * transcription → the user reviews/edits → send hands the text to the normal
 * composer pipeline (queue-vs-steer, offline queue, command id).
 *
 * - There is no auto-send path: `send()` is only legal from `reviewing`.
 * - Transcription runs on-device by default; a cloud engine is refused unless
 *   the user opted in under Settings (voice text is content — zero-knowledge
 *   applies to it too).
 * - Audio is dropped as soon as transcription returns (never persisted).
 */

export type TranscriberEngine = "on-device" | "cloud";

export interface SpeechTranscriber {
  readonly engine: TranscriberEngine;
  transcribe(audio: Uint8Array, locale: string): Promise<{ readonly text: string; readonly confidence: number | null }>;
}

export interface VoiceRecorder {
  start(): Promise<void>;
  /** Stops and returns the captured audio (kept in memory only). */
  stop(): Promise<Uint8Array>;
}

export interface VoicePrefs {
  readonly cloudDictationOptIn: boolean;
  readonly locale: string;
}

export interface ComposerSubmit {
  readonly threadId: string;
  readonly text: string;
  readonly mode: "queue" | "steer";
  readonly source: "voice";
}

export type VoiceStage =
  | { readonly stage: "idle" }
  | { readonly stage: "recording" }
  | { readonly stage: "transcribing" }
  | { readonly stage: "reviewing"; readonly transcript: string; readonly draft: string; readonly confidence: number | null }
  | { readonly stage: "handed-off"; readonly text: string }
  | { readonly stage: "cancelled" }
  | { readonly stage: "error"; readonly message: string };

export class VoicePolicyError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "VoicePolicyError";
  }
}

export const CLOUD_DICTATION_PRIVACY_COPY =
  "Cloud dictation sends your voice note to the speech provider of your phone's OS to transcribe it. On-device transcription keeps it on this phone. Off by default.";

export interface VoiceSessionDeps {
  readonly recorder: VoiceRecorder;
  readonly transcriber: SpeechTranscriber;
  readonly prefs: () => VoicePrefs;
  readonly submit: (prompt: ComposerSubmit) => Promise<void>;
}

export class VoicePromptSession {
  readonly #deps: VoiceSessionDeps;
  readonly #threadId: string;
  #stage: VoiceStage = { stage: "idle" };
  #audio: Uint8Array | null = null;

  constructor(threadId: string, deps: VoiceSessionDeps) {
    this.#threadId = threadId;
    this.#deps = deps;
    if (deps.transcriber.engine === "cloud" && !deps.prefs().cloudDictationOptIn) {
      throw new VoicePolicyError("cloud dictation requires the explicit opt-in in Settings");
    }
  }

  get stage(): VoiceStage {
    return this.#stage;
  }

  /** In-memory audio still held (always `null` once transcription returned). */
  get retainedAudio(): Uint8Array | null {
    return this.#audio;
  }

  /** Press-and-hold began. */
  async pressIn(): Promise<void> {
    if (this.#stage.stage !== "idle") throw new VoicePolicyError(`cannot record in stage ${this.#stage.stage}`);
    await this.#deps.recorder.start();
    this.#stage = { stage: "recording" };
  }

  /** Released: transcribe, then wait for the human to review. Never sends. */
  async pressOut(): Promise<VoiceStage> {
    if (this.#stage.stage !== "recording") throw new VoicePolicyError(`not recording (stage ${this.#stage.stage})`);
    this.#audio = await this.#deps.recorder.stop();
    this.#stage = { stage: "transcribing" };
    try {
      const prefs = this.#deps.prefs();
      if (this.#deps.transcriber.engine === "cloud" && !prefs.cloudDictationOptIn) {
        throw new VoicePolicyError("cloud dictation opt-in was withdrawn");
      }
      const result = await this.#deps.transcriber.transcribe(this.#audio, prefs.locale);
      this.#stage = { stage: "reviewing", transcript: result.text, draft: result.text, confidence: result.confidence };
    } catch (error) {
      this.#stage = { stage: "error", message: error instanceof Error ? error.message : "transcription failed" };
    } finally {
      this.#audio = null; // no audio persists beyond the transcription step
    }
    return this.#stage;
  }

  /** Edit-before-send is the default posture. */
  edit(draft: string): void {
    if (this.#stage.stage !== "reviewing") throw new VoicePolicyError("nothing to edit");
    this.#stage = { ...this.#stage, draft };
  }

  /** Explicit human send into the composer pipeline. */
  async send(mode: "queue" | "steer"): Promise<void> {
    const s = this.#stage;
    if (s.stage !== "reviewing") throw new VoicePolicyError("voice prompts are only sent after review");
    const text = s.draft.trim();
    if (text.length === 0) throw new VoicePolicyError("the prompt is empty");
    await this.#deps.submit({ threadId: this.#threadId, text, mode, source: "voice" });
    this.#stage = { stage: "handed-off", text };
  }

  cancel(): void {
    this.#audio = null;
    this.#stage = { stage: "cancelled" };
  }
}
