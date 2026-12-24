// @vitest-environment jsdom
import type { ReactNode } from "react";
import { act, renderHook } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, describe, expect, it, vi } from "vitest";
import { useSyncEvents } from "./useSyncEvents";

class FakeEventSource {
  static instances: FakeEventSource[] = [];
  onmessage: ((event: MessageEvent) => void) | null = null;
  close = vi.fn();
  url: string;
  withCredentials?: boolean;

  constructor(url: string, init?: EventSourceInit) {
    this.url = url;
    this.withCredentials = init?.withCredentials;
    FakeEventSource.instances.push(this);
  }
}

afterEach(() => {
  vi.unstubAllGlobals();
  FakeEventSource.instances = [];
});

function wrapperFor(queryClient: QueryClient) {
  return function Wrapper({ children }: { children: ReactNode }) {
    return (
      <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
    );
  };
}

describe("useSyncEvents", () => {
  it("invalidates gallery online and cache-fallback queries on change events", () => {
    vi.stubGlobal("EventSource", FakeEventSource);
    const queryClient = new QueryClient();
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    renderHook(() => useSyncEvents(true), {
      wrapper: wrapperFor(queryClient),
    });

    const source = FakeEventSource.instances[0];
    expect(source).toBeTruthy();
    expect(source.url).toContain("/api/events/changes");
    expect(source.withCredentials).toBe(true);

    act(() => {
      source.onmessage?.(new MessageEvent("message"));
    });

    for (const key of [
      "reading-progress",
      "bookshelf",
      "bookshelf-status",
      "recently-read",
      "gallery",
      "gallery-cache",
      "gallery-detail",
      "gallery-detail-cache",
      "gallery-pages",
      "gallery-pages-cache",
    ]) {
      expect(invalidate).toHaveBeenCalledWith({ queryKey: [key] });
    }
  });

  it("does not connect while signed out", () => {
    vi.stubGlobal("EventSource", FakeEventSource);
    const queryClient = new QueryClient();
    renderHook(() => useSyncEvents(false), {
      wrapper: wrapperFor(queryClient),
    });
    expect(FakeEventSource.instances).toHaveLength(0);
  });
});
