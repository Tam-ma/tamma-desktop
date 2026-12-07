import { expect, it } from "vitest";
import { checkManifest, MAX_FILES, MAX_FILE_BYTES } from "../src/manifest.js";

const file = (path: string, bytes = new Uint8Array()) => ({ path, bytes });
it.each([
  { files: [], code: "BAD_REQUEST", reason: "LAWH.MANIFEST.FILE_COUNT" },
  { files: Array.from({ length: MAX_FILES + 1 }, () => file("i.txt")), code: "BAD_REQUEST", reason: "LAWH.MANIFEST.FILE_COUNT" },
  { files: [file("index.html"), file("É.txt"), file("e\u0301.TXT")], code: "BAD_REQUEST", reason: "LAWH.PATH.DUPLICATE" },
  { files: [file("news.txt")], code: "BAD_REQUEST", reason: "LAWH.MANIFEST.INDEX_REQUIRED" },
  { files: [file("_lawh/notes.txt")], code: "BAD_REQUEST", reason: "LAWH.PATH.INVALID" },
  { files: [file("news.exe")], code: "UNPROCESSABLE", reason: "LAWH.MIME.UNSUPPORTED" },
  { files: [file("index.html", new Uint8Array(MAX_FILE_BYTES + 1))], code: "TOO_LARGE", reason: "LAWH.FILE.TOO_LARGE" },
])("rejects the upload with $reason", async ({ files, code, reason }) => {
  expect(await checkManifest(files)).toEqual({ ok: false, code, reason });
});

it("normalizes accepted asset names and records the digest of the stored bytes", async () => {
  const result = await checkManifest([file("index.html"), file("cafe\u0301.TXT", new TextEncoder().encode("abc"))]);
  expect(result.ok && result.files[1]).toMatchObject({
    path: "café.TXT", mime: "text/plain; charset=utf-8",
    sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
  });
});
