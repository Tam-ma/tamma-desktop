import { createDemoApp } from "../../src/app/demo";
import { SerializedMemoryStorage } from "../../src/queue/storage";
import { fakeClock, RecordingNotifier, seededRandomBytes, sha256 } from "./doubles";

export async function demo(options: { storage?: SerializedMemoryStorage } = {}) {
  const clock = fakeClock();
  const notifier = new RecordingNotifier();
  const storage = options.storage ?? new SerializedMemoryStorage();
  let keyCounter = 0;
  const app = await createDemoApp({
    now: clock.now,
    randomBytes: seededRandomBytes(11),
    notifier,
    storage,
    pairing: {
      sha256,
      newNonce: () => "nonce-fixed-for-tests",
      generateDeviceKeys: async () => {
        keyCounter += 1;
        return { deviceId: `device_test_${keyCounter}`, jkt: "j".repeat(43), noiseFingerprint: "n".repeat(43) };
      },
    },
  });
  return { ...app, clock, notifier, storage };
}
