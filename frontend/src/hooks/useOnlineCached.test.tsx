// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { renderHook, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { ReactNode } from "react";
import { useOnlineThenCached } from "./useOnlineCached";

function createClient() {
  return new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
}

function wrapper(client: QueryClient) {
  return ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>{children}</QueryClientProvider>
  );
}

const onlineKey = ["online-pages", 1, "tok"] as const;
const cacheKey = ["cached-pages", 1, "tok"] as const;

afterEach(() => {
  vi.restoreAllMocks();
});

describe("useOnlineThenCached placeholder retention", () => {
  it("evicts the placeholder copy once online data wins", async () => {
    const client = createClient();
    let resolveOnline!: (value: string[]) => void;
    const online = new Promise<string[]>((resolve) => { resolveOnline = resolve; });
    const { result } = renderHook(
      () => useOnlineThenCached<string[]>({
        enabled: true,
        onlineKey,
        cacheKey,
        onlineFn: () => online,
        cacheFn: async () => ["cached"],
        useCacheAsPlaceholder: true,
      }),
      { wrapper: wrapper(client) },
    );

    await waitFor(() => expect(result.current.data).toEqual(["cached"]));
    resolveOnline(["online"]);
    await waitFor(() => expect(result.current.data).toEqual(["online"]));
    expect(result.current.source).toBe("online");

    await waitFor(() => {
      expect(client.getQueryData(cacheKey)).toBeUndefined();
    });
    expect(client.getQueryData(onlineKey)).toEqual(["online"]);
    client.clear();
  });

  it("keeps the cache fallback available while offline", async () => {
    vi.spyOn(navigator, "onLine", "get").mockReturnValue(false);
    const client = createClient();
    const { result } = renderHook(
      () => useOnlineThenCached<string[]>({
        enabled: true,
        onlineKey,
        cacheKey,
        onlineFn: async () => ["online"],
        cacheFn: async () => ["cached"],
        useCacheAsPlaceholder: true,
      }),
      { wrapper: wrapper(client) },
    );

    await waitFor(() => expect(result.current.data).toEqual(["cached"]));
    expect(result.current.isFallback).toBe(true);
    expect(client.getQueryData(cacheKey)).toEqual(["cached"]);
    client.clear();
  });
});
