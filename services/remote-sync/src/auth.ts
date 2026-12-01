import type { Env } from "./types.ts";

export const NO_STORE_HEADERS = {
  "Cache-Control": "no-store",
  "Content-Type": "application/json; charset=utf-8",
};

export function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: NO_STORE_HEADERS,
  });
}

function timingSafeEqualUtf8(a: string, b: string): boolean {
  const encoder = new TextEncoder();
  const aBytes = encoder.encode(a);
  const bBytes = encoder.encode(b);
  const maxLen = Math.max(aBytes.length, bBytes.length);
  let diff = aBytes.length ^ bBytes.length;
  for (let i = 0; i < maxLen; i += 1) {
    const x = i < aBytes.length ? aBytes[i] : 0;
    const y = i < bBytes.length ? bBytes[i] : 0;
    diff |= x ^ y;
  }
  return diff === 0;
}

export function authorizeRequest(request: Request, env: Env): Response | null {
  const expected = env.API_TOKEN;
  if (!expected || expected.length === 0) {
    return jsonResponse({ error: "Server API_TOKEN is not configured" }, 500);
  }
  const auth = request.headers.get("Authorization");
  if (!auth || !auth.startsWith("Bearer ")) {
    return jsonResponse({ error: "Missing Bearer authorization token" }, 401);
  }
  const provided = auth.slice("Bearer ".length).trim();
  if (!timingSafeEqualUtf8(provided, expected)) {
    return jsonResponse({ error: "Invalid authorization token" }, 401);
  }
  return null;
}
