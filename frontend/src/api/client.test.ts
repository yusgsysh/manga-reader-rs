import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  apiDelete,
  apiGet,
  getAccessToken,
  getAuthEpoch,
  setAccessToken,
  setUnauthorizedHandler,
} from "./client";

const fetchMock = vi.fn();
const originalFetch = globalThis.fetch;

beforeEach(() => {
  fetchMock.mockReset();
  globalThis.fetch = fetchMock as unknown as typeof fetch;
});

afterEach(() => {
  globalThis.fetch = originalFetch;
  setAccessToken(null);
  setUnauthorizedHandler(null);
});

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

describe("request body handling", () => {
  it("parses a JSON body", async () => {
    fetchMock.mockResolvedValue(jsonResponse({ ok: true }));
    await expect(apiGet<{ ok: boolean }>("/api/bookshelf")).resolves.toEqual({ ok: true });
  });

  // A handler may legitimately answer 204; that must resolve, not throw a
  // JSON syntax error that the caller cannot distinguish from a real failure.
  it("resolves undefined for a no-content response", async () => {
    fetchMock.mockResolvedValue(new Response(null, { status: 204 }));
    await expect(apiDelete<void>("/api/prefill/abc")).resolves.toBeUndefined();
  });

  it("resolves undefined for an empty 200 body", async () => {
    fetchMock.mockResolvedValue(
      new Response("", { status: 200, headers: { "Content-Length": "0" } }),
    );
    await expect(apiDelete<void>("/api/prefill/abc")).resolves.toBeUndefined();
  });

  it("surfaces the server error message and schedules a session reset on 401", async () => {
    const reset = vi.fn();
    setUnauthorizedHandler(reset);
    fetchMock.mockResolvedValue(jsonResponse({ error: "invalid token" }, 401));

    await expect(apiGet("/api/bookshelf")).rejects.toMatchObject({
      status: 401,
      message: "invalid token",
    });
    // notifyUnauthorized coalesces into a microtask.
    await Promise.resolve();
    expect(reset).toHaveBeenCalledTimes(1);
  });

  it("refreshes an expired access token and retries the request", async () => {
    setAccessToken("expired-token");
    let refreshCalls = 0;
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith("/api/auth/refresh")) {
        refreshCalls += 1;
        return jsonResponse({ access_token: "fresh-token" });
      }
      const authorization = new Headers(init?.headers).get("Authorization");
      if (authorization === "Bearer expired-token") {
        return jsonResponse({ error: "unauthorized" }, 401);
      }
      expect(authorization).toBe("Bearer fresh-token");
      return jsonResponse({ ok: true });
    });

    await expect(apiGet("/api/bookshelf")).resolves.toEqual({ ok: true });
    expect(refreshCalls).toBe(1);
    expect(getAccessToken()).toBe("fresh-token");
  });

  it("keeps the session and caches when refresh fails transiently", async () => {
    setAccessToken("expired-token");
    const reset = vi.fn();
    setUnauthorizedHandler(reset);
    fetchMock.mockImplementation(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/api/bookshelf")) {
        return jsonResponse({ error: "unauthorized" }, 401);
      }
      if (url.endsWith("/api/auth/refresh")) {
        return jsonResponse({ error: "temporary outage" }, 503);
      }
      return jsonResponse({}, 404);
    });

    await expect(apiGet("/api/bookshelf")).rejects.toMatchObject({
      status: 401,
    });
    await Promise.resolve();
    expect(reset).not.toHaveBeenCalled();
    expect(getAccessToken()).toBe("expired-token");
  });

  it("clears the session when the refresh credential is rejected", async () => {
    setAccessToken("expired-token");
    const reset = vi.fn();
    setUnauthorizedHandler(reset);
    fetchMock.mockImplementation(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/api/bookshelf")) {
        return jsonResponse({ error: "unauthorized" }, 401);
      }
      if (url.endsWith("/api/auth/refresh")) {
        return jsonResponse({ error: "invalid refresh token" }, 401);
      }
      return jsonResponse({}, 404);
    });

    await expect(apiGet("/api/bookshelf")).rejects.toMatchObject({
      status: 401,
    });
    await Promise.resolve();
    expect(reset).toHaveBeenCalledTimes(1);
    expect(getAccessToken()).toBeNull();
  });

  it("changes the auth epoch only when crossing the signed-in boundary", () => {
    setAccessToken(null);
    const signedOut = getAuthEpoch();
    setAccessToken("token-a");
    expect(getAuthEpoch()).toBe(signedOut + 1);
    setAccessToken("token-b");
    expect(getAuthEpoch()).toBe(signedOut + 1);
    setAccessToken(null);
    expect(getAuthEpoch()).toBe(signedOut + 2);
  });

  it("coalesces concurrent 401s into one refresh rotation", async () => {
    setAccessToken("expired-token");
    let refreshCalls = 0;
    fetchMock.mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith("/api/auth/refresh")) {
        refreshCalls += 1;
        return jsonResponse({ access_token: "fresh-token" });
      }
      if (new Headers(init?.headers).get("Authorization") === "Bearer expired-token") {
        return jsonResponse({ error: "unauthorized" }, 401);
      }
      return jsonResponse({ ok: true });
    });

    await expect(Promise.all([apiGet("/api/bookshelf"), apiGet("/api/prefill")])).resolves.toEqual([
      { ok: true },
      { ok: true },
    ]);
    expect(refreshCalls).toBe(1);
  });
});
