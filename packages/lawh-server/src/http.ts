import { notFoundHeaders } from "@tamma/lawh-viewer";

export type ErrorCode = "NOT_FOUND" | "FORBIDDEN_ORIGIN" | "UNAUTHENTICATED" | "BAD_REQUEST" | "CONFLICT" | "UNPROCESSABLE" | "METHOD_NOT_ALLOWED" | "TOO_LARGE";

const STATUS: Record<ErrorCode, number> = {
  NOT_FOUND: 404,
  FORBIDDEN_ORIGIN: 403,
  UNAUTHENTICATED: 401,
  BAD_REQUEST: 400,
  CONFLICT: 409,
  UNPROCESSABLE: 422,
  METHOD_NOT_ALLOWED: 405,
  TOO_LARGE: 413,
};

const JSON_HEADERS = {
  "content-type": "application/json; charset=utf-8",
  "cache-control": "no-store",
  "x-content-type-options": "nosniff",
  "referrer-policy": "no-referrer",
};

export function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), { status, headers: JSON_HEADERS });
}

/** One shape per code; 404 carries no detail so unknown and unauthorized are identical. */
export function fail(code: ErrorCode, data?: Record<string, unknown>): Response {
  const body = code === "NOT_FOUND" || data === undefined ? { error: code } : { error: code, ...data };
  return json(body, STATUS[code]);
}

export function contentNotFound(): Response {
  return new Response("not found", { status: 404, headers: notFoundHeaders() });
}

/**
 * Reads a JSON object body with a hard byte cap enforced while streaming: an oversized
 * `Content-Length` is refused before reading, and a body without one is aborted as soon as
 * the running total passes `maxBytes` (nothing beyond the cap is buffered or decoded).
 */
export async function readJson(request: Request, maxBytes: number): Promise<Record<string, unknown> | null> {
  const declared = request.headers.get("content-length");
  if (declared !== null && (!/^\d{1,15}$/.test(declared) || Number(declared) > maxBytes)) return null;
  if (!request.body) return null;
  const reader = request.body.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    total += value.byteLength;
    if (total > maxBytes) {
      await reader.cancel();
      return null;
    }
    chunks.push(value);
  }
  const bytes = new Uint8Array(total);
  let at = 0;
  for (const c of chunks) {
    bytes.set(c, at);
    at += c.byteLength;
  }
  try {
    const v: unknown = JSON.parse(new TextDecoder().decode(bytes));
    return typeof v === "object" && v !== null && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}
