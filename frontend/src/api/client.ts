// Production builds default to same-origin /api/* (the Docker build also sets
// VITE_API_BASE_URL="" explicitly). The bare `bun dev` server has no proxy,
// so development keeps the local backend as its default.
const API_BASE_URL =
  import.meta.env.VITE_API_BASE_URL ??
  (import.meta.env.DEV ? "http://localhost:8080" : "");

// The short-lived JWT returned by /api/auth/login is kept in memory for the
// standard Authorization header. The browser also receives it in an HttpOnly
// cookie for images/SSE/downloads; the separate rotating refresh token stays in
// an HttpOnly cookie scoped to /api/auth.
let accessToken: string | null = null;
let refreshPromise: Promise<string> | null = null;
// Increments whenever the browser crosses the signed-in/signed-out boundary.
// Async cache writers capture it before their request and discard the result
// if the session changed, so a save started by one account can never repopulate
// caches after logout or a different login.
let authEpoch = 0;

export function setAccessToken(token: string | null): void {
  const wasSignedOut = accessToken === null;
  const signedOut = token === null;
  if (wasSignedOut !== signedOut) authEpoch++;
  accessToken = token;
}

export function getAccessToken(): string | null {
  return accessToken;
}

export function getAuthEpoch(): number {
  return authEpoch;
}

function pathname(path: string): string {
  try {
    return new URL(path, window.location.origin).pathname;
  } catch {
    return path.split("?", 1)[0];
  }
}

// These endpoints either create a session, validate a one-time credential, or
// perform refresh themselves. Retrying them after a 401 would loop or turn an
// expected credential error into a global logout.
function canRefreshOn401(path: string): boolean {
  const pathnameValue = pathname(path);
  if (pathnameValue === "/api/auth/refresh" || pathnameValue === "/api/auth/status") {
    return false;
  }
  return ![
    "/api/auth/login",
    "/api/auth/totp/verify",
    "/api/auth/passkey/login/begin",
    "/api/auth/passkey/login/finish",
  ].includes(pathnameValue);
}

async function requestRefresh(): Promise<string> {
  const res = await fetch(buildApiUrl("/api/auth/refresh"), {
    method: "POST",
    credentials: "include",
  });
  if (!res.ok) {
    let message = `Request failed (${res.status})`;
    try {
      const body = (await res.json()) as { error?: string };
      if (body.error) message = body.error;
    } catch {
      // ignore parse error
    }
    throw new ApiRequestError(res.status, message);
  }
  const body = (await res.json()) as { access_token?: string };
  if (!body.access_token) {
    throw new ApiRequestError(500, "refresh response missing access_token");
  }
  setAccessToken(body.access_token);
  return body.access_token;
}

// Concurrent 401s share one rotation so two parallel queries cannot redeem the
// same single-use refresh token.
function refreshAccessToken(): Promise<string> {
  if (!refreshPromise) {
    refreshPromise = requestRefresh().finally(() => {
      refreshPromise = null;
    });
  }
  return refreshPromise;
}

let unauthorizedHandler: (() => void) | null = null;
let unauthorizedScheduled = false;

/** Registers the single auth-state reset used by concurrent 401 responses. */
export function setUnauthorizedHandler(handler: (() => void) | null): void {
  unauthorizedHandler = handler;
}

// Coalesce a burst of 401s (several queries failing together) into one
// redirect. Without this every request would race to navigate to /login.
function notifyUnauthorized(): void {
  accessToken = null;
  authEpoch++;
  if (unauthorizedScheduled) return;
  unauthorizedScheduled = true;
  queueMicrotask(() => {
    unauthorizedScheduled = false;
    unauthorizedHandler?.();
  });
}

export class ApiRequestError extends Error {
  status: number;

  constructor(status: number, message: string) {
    super(message);
    this.name = "ApiRequestError";
    this.status = status;
  }
}

/** Encodes one dynamic path segment; callers must not pre-encode values. */
export function encodePathSegment(value: string | number): string {
  return encodeURIComponent(String(value));
}

export function buildApiUrl(
  path: string,
  params?: Record<string, string | number | undefined>,
): string {
  const url = API_BASE_URL
    ? new URL(path, API_BASE_URL)
    : new URL(path, window.location.origin);
  if (params) {
    for (const [key, value] of Object.entries(params)) {
      if (value !== undefined && value !== "") {
        url.searchParams.set(key, String(value));
      }
    }
  }
  return url.toString();
}

async function fetchOnce(path: string, init?: RequestInit): Promise<Response> {
  // Same-origin requests send the HttpOnly cookie by default. In the Vite
  // dev setup the API is cross-origin (5173 -> 8080) and needs an explicit
  // credentials mode. Keep the original init object otherwise so existing
  // callers/tests see an unchanged fetch contract.
  const crossOrigin =
    typeof window !== "undefined" &&
    new URL(path, window.location.origin).origin !== window.location.origin;

  let nextInit = init;
  if (accessToken || crossOrigin) {
    const headers = new Headers(init?.headers);
    if (accessToken && !headers.has("Authorization")) {
      headers.set("Authorization", `Bearer ${accessToken}`);
    }
    nextInit = {
      ...init,
      headers,
      credentials: init?.credentials ?? "include",
    };
  }
  return fetch(path, nextInit);
}

async function readResponseError(res: Response): Promise<ApiRequestError> {
  let message = `Request failed (${res.status})`;
  try {
    const body = await res.json();
    if (body.error) message = body.error;
  } catch {
    // ignore parse error
  }
  return new ApiRequestError(res.status, message);
}

export async function fetchChecked(path: string, init?: RequestInit): Promise<Response> {
  let res = await fetchOnce(path, init);
  if (res.status === 401 && canRefreshOn401(path)) {
    // Read the original error before consuming the response in a refresh retry.
    const originalError = await readResponseError(res);
    try {
      await refreshAccessToken();
    } catch (cause) {
      // Only an explicitly rejected refresh credential means the session is
      // gone. A network failure or 5xx is transient: keep the refresh cookie
      // and the cached session so the next request can retry instead of
      // logging the user out and wiping every cache.
      const status =
        cause instanceof ApiRequestError ? cause.status : 0;
      const permanent =
        status >= 400 && status < 500 && status !== 408 && status !== 429;
      if (permanent) notifyUnauthorized();
      throw originalError;
    }
    res = await fetchOnce(path, init);
  }
  if (!res.ok) {
    const err = await readResponseError(res);
    if (res.status === 401 && canRefreshOn401(path)) {
      notifyUnauthorized();
    }
    throw err;
  }
  return res;
}

async function request<T>(
  path: string,
  init?: RequestInit,
): Promise<T> {
  const res = await fetchChecked(path, init);
  // No-content responses carry no JSON body. Parsing one would throw a syntax
  // error and turn a successful DELETE into a rejected promise, so report the
  // absent body as undefined instead.
  if (res.status === 204 || res.status === 205 || res.headers.get("Content-Length") === "0") {
    return undefined as T;
  }
  return res.json() as Promise<T>;
}

export function apiGet<T>(
  path: string,
  params?: Record<string, string | number | undefined>,
): Promise<T> {
  return request<T>(buildApiUrl(path, params));
}

export function apiPost<T>(
  path: string,
  params?: Record<string, string | number | undefined>,
): Promise<T> {
  return request<T>(buildApiUrl(path, params), { method: "POST" });
}

export function apiPostJson<T>(path: string, body?: unknown): Promise<T> {
  return request<T>(buildApiUrl(path), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
}

export function apiPut<T>(path: string, body?: unknown): Promise<T> {
  return request<T>(buildApiUrl(path), {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
}

export function apiPatchJson<T>(path: string, body?: unknown): Promise<T> {
  return request<T>(buildApiUrl(path), {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
}

export function apiDelete<T>(path: string): Promise<T> {
  return request<T>(buildApiUrl(path), { method: "DELETE" });
}

export async function apiHead(
  path: string,
  params?: Record<string, string | number | undefined>,
): Promise<Response> {
  return fetchChecked(buildApiUrl(path, params), { method: "HEAD" });
}
