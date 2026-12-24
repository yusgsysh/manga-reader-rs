// @vitest-environment jsdom
import type { ReactNode } from "react";
import { act, renderHook } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { updateReadingProgress } from "../../api/progress";
import { setAccessToken } from "../../api/client";
import type { ReadingProgress } from "../../types/reader";
import { useReadingProgressSync } from "./useReadingProgressSync";

vi.mock("../../api/progress", () => ({
  updateReadingProgress: vi.fn(),
}));

const updateMock = vi.mocked(updateReadingProgress);

function progress(page: number): ReadingProgress {
  return {
    gallery_id: 1,
    token: "tok",
    current_page: page,
    progress: page / 10,
    completed: false,
    created_at: null,
    updated_at: "2026-01-01T00:00:00Z",
  };
}

function wrapperFor(queryClient: QueryClient) {
  return function Wrapper({ children }: { children: ReactNode }) {
    return (
      <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
    );
  };
}

beforeEach(() => {
  updateMock.mockReset();
});

afterEach(() => {
  vi.useRealTimers();
  setAccessToken(null);
});

describe("useReadingProgressSync", () => {
  it("does not flush or overwrite progress before the page total is known", async () => {
    const queryClient = new QueryClient();
    queryClient.setQueryData(["reading-progress", 1, "tok"], progress(5));
    const { unmount } = renderHook(
      () => useReadingProgressSync(1, "tok", 0, 0),
      { wrapper: wrapperFor(queryClient) },
    );

    unmount();
    await Promise.resolve();
    expect(updateMock).not.toHaveBeenCalled();
    expect(
      queryClient.getQueryData<ReadingProgress>(["reading-progress", 1, "tok"])
        ?.current_page,
    ).toBe(5);
  });

  it("ignores an older save that resolves after a newer one", async () => {
    vi.useFakeTimers();
    const resolvers: Array<(value: ReadingProgress) => void> = [];
    updateMock.mockImplementation(
      () =>
        new Promise<ReadingProgress>((resolve) => {
          resolvers.push(resolve);
        }),
    );
    const queryClient = new QueryClient();
    const { result, unmount } = renderHook(
      () => useReadingProgressSync(1, "tok", 10, 0),
      { wrapper: wrapperFor(queryClient) },
    );

    act(() => result.current.onPageChange(3));
    await act(async () => {
      vi.advanceTimersByTime(800);
    });
    expect(updateMock).toHaveBeenCalledTimes(1);

    act(() => result.current.onPageChange(7));
    await act(async () => {
      vi.advanceTimersByTime(800);
    });
    expect(updateMock).toHaveBeenCalledTimes(2);

    await act(async () => {
      resolvers[1](progress(7));
      await Promise.resolve();
    });
    expect(
      queryClient.getQueryData<ReadingProgress>(["reading-progress", 1, "tok"])
        ?.current_page,
    ).toBe(7);

    await act(async () => {
      resolvers[0](progress(3));
      await Promise.resolve();
    });
    expect(
      queryClient.getQueryData<ReadingProgress>(["reading-progress", 1, "tok"])
        ?.current_page,
    ).toBe(7);

    updateMock.mockResolvedValue(progress(7));
    await act(async () => {
      unmount();
    });
  });

  it("does not repopulate caches with a save that completes after logout", async () => {
    vi.useFakeTimers();
    setAccessToken("signed-in-token");
    let resolveSave: (value: ReadingProgress) => void = () => {};
    updateMock.mockImplementation(
      () =>
        new Promise<ReadingProgress>((resolve) => {
          resolveSave = resolve;
        }),
    );
    const queryClient = new QueryClient();
    queryClient.setQueryData(["reading-progress", 1, "tok"], progress(2));
    const { result, unmount } = renderHook(
      () => useReadingProgressSync(1, "tok", 10, 2),
      { wrapper: wrapperFor(queryClient) },
    );

    act(() => result.current.onPageChange(4));
    await act(async () => {
      vi.advanceTimersByTime(800);
    });

    setAccessToken(null);
    queryClient.removeQueries({ queryKey: ["reading-progress", 1, "tok"] });
    await act(async () => {
      resolveSave(progress(4));
      await Promise.resolve();
    });
    expect(
      queryClient.getQueryData(["reading-progress", 1, "tok"]),
    ).toBeUndefined();

    updateMock.mockResolvedValue(progress(4));
    await act(async () => {
      unmount();
    });
  });
});
