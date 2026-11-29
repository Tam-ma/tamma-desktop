import { RELAY_ERROR_HTTP_STATUS, RELAY_ERROR_MESSAGES, type RelayErrorBody, type RelayErrorCode } from "@tamma/saqr-protocol/protocol";

export function jsonResponse(body: unknown, status = 200, headers: Record<string, string> = {}): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json; charset=utf-8", "cache-control": "no-store", ...headers },
  });
}

/** Typed, content-free error response. */
export function errorResponse(code: RelayErrorCode): Response {
  const body: RelayErrorBody = { error: { code, message: RELAY_ERROR_MESSAGES[code] } };
  return jsonResponse(body, RELAY_ERROR_HTTP_STATUS[code] ?? 400);
}
