import { expect, it } from "vitest";
import { bearer, issueSession, seedBytes, verifySession } from "../src/session.js";
import { APP, SEED } from "./harness/runtime.js";

it("reads a bearer session until the exact expiration and binds it to its issuing key", async () => {
  const claims = { account: "reader", tenantId: "team", expiresAt: 200 };
  const token = await issueSession(SEED, claims);
  const request = new Request(APP, { headers: { authorization: "Bearer " + token } });
  expect(await verifySession(SEED, bearer(request), 199)).toEqual(claims);
  expect(await verifySession(SEED, token, 200)).toBeNull();
  expect(await verifySession("01".repeat(32), token, 199)).toBeNull();
  expect(bearer(new Request(APP))).toBeNull();
});

it.each(["abc", "01".repeat(31), "zz".repeat(32)])("rejects an invalid signing seed", seed => {
  expect(() => seedBytes(seed)).toThrow("32 bytes of hex");
});

it.each([{ account: "", tenantId: "team" }, { account: "reader", tenantId: "bad tenant" }])("refuses an invalid subject", async subject => {
  await expect(issueSession(SEED, { ...subject, expiresAt: 200 })).rejects.toThrow(RangeError);
});
