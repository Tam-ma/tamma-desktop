import { expect, it } from "vitest";
import { base64UrlDecode, base64UrlEncode, fromHex, toArrayBuffer, toHex, utf8, webSha256 } from "../src/bytes.js";
import { normalizeSas, sasMatches } from "../src/sas.js";

it.each(["", "f", "fo", "foo", "foob", "🪶"])("round-trips %j through both wire encodings", (text) => {
  const bytes = utf8(text);
  const hex = Buffer.from(text).toString("hex");
  const b64 = Buffer.from(text).toString("base64url");
  expect(toHex(bytes)).toBe(hex);
  expect(fromHex(hex.toUpperCase())).toEqual(bytes);
  expect(base64UrlEncode(bytes)).toBe(b64);
  expect(base64UrlDecode(b64)).toEqual(bytes);
});

it.each(["a", "ab=", "/A", "+A", "a b"])("rejects invalid base64url %j", text => {
  expect(base64UrlDecode(text)).toBeNull();
});

it.each(["0", "fg", " 0"])("rejects invalid hexadecimal %j", text => {
  expect(() => fromHex(text)).toThrow(TypeError);
});

it("copies only the bytes in the view and hashes them independently of surrounding storage", async () => {
  const view = utf8("XabcY").subarray(1, 4);
  const copy = toArrayBuffer(view);
  expect(toHex(await webSha256(view))).toBe("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
  view.fill(0);
  expect(new TextDecoder().decode(copy)).toBe("abc");
});

it("matches the four displayed SAS characters with Crockford aliases", () => {
  expect(normalizeSas("o-i l Z")).toBe("011Z");
  expect(sasMatches("011Z", "o-i l z")).toBe(true);
  for (const wrong of ["011", "011ZZ", "011Y"]) expect(sasMatches("011Z", wrong)).toBe(false);
});
