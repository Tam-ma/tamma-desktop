/**
 * Expo-backed platform adapters (device builds only — tests use the doubles
 * in `test/support`). Kept to the minimal native set from the D7-4 dev notes:
 * camera/QR, secure store, SQLite, notifications registry, crypto.
 *
 * Adapters that need native modules not shipped by Expo (ActivityKit / Live
 * Updates, on-device speech, Noise/XChaCha20, hardware DPoP keys) are looked
 * up on `NativeModules`; when absent they report "unavailable" honestly
 * instead of pretending.
 */

import * as Crypto from "expo-crypto";
import * as Notifications from "expo-notifications";
import * as SecureStore from "expo-secure-store";
import * as SQLite from "expo-sqlite";
import { NativeModules } from "react-native";

import type { RandomBytes } from "../core/uuidv7";
import type { Sha256 } from "../core/bytes";
import type { LocalNotifier } from "../push/wake";
import type { LiveActivityBridge, LiveActivityOp } from "../push/liveActivity";
import type { QueueItem } from "../queue/engine";
import type { DurableQueueStorage } from "../queue/storage";
import type { SpeechTranscriber } from "../voice/voicePrompt";

export const expoRandomBytes: RandomBytes = (length) => Crypto.getRandomValues(new Uint8Array(length));

export const expoSha256: Sha256 = async (data) => {
  const copy = new Uint8Array(data.byteLength);
  copy.set(data);
  return new Uint8Array(await Crypto.digest(Crypto.CryptoDigestAlgorithm.SHA256, copy));
};

/** Small secrets and preferences (Keychain / Keystore-backed). */
export const secureKeyValue = {
  get: (key: string) => SecureStore.getItemAsync(key),
  set: (key: string, value: string) => SecureStore.setItemAsync(key, value, { keychainAccessible: SecureStore.AFTER_FIRST_UNLOCK_THIS_DEVICE_ONLY }),
  remove: (key: string) => SecureStore.deleteItemAsync(key),
};

/** Seals the queue snapshot with a device-held key before it reaches disk. */
export interface AtRestCipher {
  seal(plaintext: string): Promise<string>;
  open(sealed: string): Promise<string>;
}

export class SqliteQueueStorage implements DurableQueueStorage {
  readonly #db: SQLite.SQLiteDatabase;
  readonly #cipher: AtRestCipher;

  constructor(cipher: AtRestCipher, databaseName = "tamma-queue.db") {
    this.#cipher = cipher;
    this.#db = SQLite.openDatabaseSync(databaseName);
    this.#db.execSync("PRAGMA journal_mode = WAL; CREATE TABLE IF NOT EXISTS queue_snapshot (id INTEGER PRIMARY KEY CHECK (id = 1), body TEXT NOT NULL);");
  }

  async load(): Promise<readonly QueueItem[]> {
    const row = await this.#db.getFirstAsync<{ body: string }>("SELECT body FROM queue_snapshot WHERE id = 1");
    return row ? (JSON.parse(await this.#cipher.open(row.body)) as QueueItem[]) : [];
  }

  async save(items: readonly QueueItem[]): Promise<void> {
    const body = await this.#cipher.seal(JSON.stringify(items));
    await this.#db.runAsync("INSERT INTO queue_snapshot (id, body) VALUES (1, ?) ON CONFLICT(id) DO UPDATE SET body = excluded.body", body);
  }
}

export const expoNotifier: LocalNotifier = {
  async present(n) {
    await Notifications.scheduleNotificationAsync({
      identifier: n.id,
      content: {
        title: n.title,
        body: n.body,
        data: { deepLink: n.deepLink },
        threadIdentifier: n.category,
        interruptionLevel: n.timeSensitive ? "timeSensitive" : "active",
      },
      trigger: null,
    });
  },
  dismiss: (id) => Notifications.dismissNotificationAsync(id),
  async setBadge(count) {
    await Notifications.setBadgeCountAsync(count);
  },
};

/**
 * Subscribe to content-free wake pushes. Only the data dictionary is handed
 * on; `WakeHandler.handle` refuses anything but `{ wakeCode }`.
 */
export function subscribeToWakePushes(onWake: (data: unknown) => void): () => void {
  const subscription = Notifications.addNotificationReceivedListener((notification) => {
    onWake(notification.request.content.data);
  });
  return () => subscription.remove();
}

/** Device push token for `push.token.register` (only after pairing approval). */
export async function devicePushToken(): Promise<{ platform: "apns" | "fcm"; token: string } | null> {
  const token = await Notifications.getDevicePushTokenAsync();
  if (typeof token.data !== "string") return null;
  return { platform: token.type === "ios" ? "apns" : "fcm", token: token.data };
}

interface NativeLiveActivityModule {
  apply(opsJson: string): Promise<void>;
}

/** ActivityKit / Android Live Updates bridge, if the native module is linked. */
export function nativeLiveActivityBridge(): LiveActivityBridge | null {
  const mod = (NativeModules as Record<string, unknown>)["TammaLiveActivity"] as NativeLiveActivityModule | undefined;
  if (!mod || typeof mod.apply !== "function") return null;
  return { apply: (ops: readonly LiveActivityOp[]) => mod.apply(JSON.stringify(ops)) };
}

interface NativeSpeechModule {
  transcribe(audioBase64: string, locale: string): Promise<{ text: string; confidence: number | null }>;
}

/** On-device speech recogniser (Apple Speech / Android SpeechRecognizer), if linked. */
export function nativeOnDeviceTranscriber(toBase64: (bytes: Uint8Array) => string): SpeechTranscriber | null {
  const mod = (NativeModules as Record<string, unknown>)["TammaOnDeviceSpeech"] as NativeSpeechModule | undefined;
  if (!mod || typeof mod.transcribe !== "function") return null;
  return { engine: "on-device", transcribe: (audio, locale) => mod.transcribe(toBase64(audio), locale) };
}

interface NativeDeviceKeysModule {
  generate(): Promise<{ deviceId: string; jkt: string; noiseFingerprint: string }>;
}

/** Hardware-backed DPoP + Noise device keys (Secure Enclave / Android Keystore), via D7-1's native module. */
export async function generateHardwareDeviceKeys() {
  const mod = (NativeModules as Record<string, unknown>)["TammaDeviceKeys"] as NativeDeviceKeysModule | undefined;
  if (!mod || typeof mod.generate !== "function") {
    throw new Error("hardware-backed device keys are not available in this build");
  }
  return mod.generate();
}
