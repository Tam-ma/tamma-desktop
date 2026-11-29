/**
 * Human write protection on the app origin: every state-changing request must carry the
 * exact app `Origin` and same-origin fetch metadata. This blocks cross-site form posts,
 * requests from the content origin (published HTML) and opaque sandboxed frames (`null`).
 */

const WRITE_METHODS = new Set(["POST", "PUT", "PATCH", "DELETE"]);

export function isWrite(method: string): boolean {
  return WRITE_METHODS.has(method.toUpperCase());
}

export function humanWriteAllowed(request: Request, appOrigin: string): boolean {
  if (!isWrite(request.method)) return true;
  const origin = request.headers.get("origin");
  const site = request.headers.get("sec-fetch-site");
  return origin !== null && origin === appOrigin && site === "same-origin";
}
