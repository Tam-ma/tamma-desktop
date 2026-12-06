import { describe, expect, it } from "vitest";
import { juiceAuthorizeUrl, normalizeJuiceStatus } from "./juice";

describe("Juice connector status", () => {
  it("reads every field the daemon reports", () => {
    expect(
      normalizeJuiceStatus({
        connected: true,
        method: "oauth",
        sign_in: "failed",
        sign_in_error: "denied",
        sign_in_message: "The sign-in was not approved in the browser.",
        store_available: true,
      }),
    ).toEqual({
      connected: true,
      method: "oauth",
      signIn: "failed",
      signInError: "denied",
      signInMessage: "The sign-in was not approved in the browser.",
      storeAvailable: true,
    });
    expect(normalizeJuiceStatus({ connected: true, method: "api_key", sign_in: "waiting", store_available: true })).toMatchObject({
      method: "api_key",
      signIn: "waiting",
      signInError: null,
      signInMessage: null,
    });
  });

  it.each([null, undefined, "text", 7, [], {}, { connected: "yes", method: "password", sign_in: "done", sign_in_error: " ", store_available: 1 }])(
    "reads %j as not connected with nothing saved",
    (raw) => {
      expect(normalizeJuiceStatus(raw)).toEqual({
        connected: false,
        method: null,
        signIn: "idle",
        signInError: null,
        signInMessage: null,
        storeAvailable: false,
      });
    },
  );

  it("accepts only a secure web link as the sign-in page", () => {
    expect(juiceAuthorizeUrl({ authorize_url: "https://auth.example.test/authorize?state=s" })).toBe("https://auth.example.test/authorize?state=s");
    for (const raw of [null, {}, { authorize_url: "" }, { authorize_url: 3 }, { authorize_url: "http://auth.example.test/a" }, { authorize_url: "javascript:alert(1)" }, { authorize_url: "not a link" }]) {
      expect(juiceAuthorizeUrl(raw)).toBeNull();
    }
  });
});
