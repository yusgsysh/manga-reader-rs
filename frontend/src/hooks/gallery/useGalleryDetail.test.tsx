// @vitest-environment jsdom
import type { ReactNode } from "react";
import { act, renderHook, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, describe, expect, it, vi } from "vitest";
import { addToBookshelf, removeFromBookshelf } from "../../api/bookshelf";
import { useBookshelfToggle } from "./useGalleryDetail";

vi.mock("../../api/bookshelf", () => ({
  addToBookshelf: vi.fn(),
  removeFromBookshelf: vi.fn(),
  getBookshelfStatus: vi.fn(),
}));

const addMock = vi.mocked(addToBookshelf);
const removeMock = vi.mocked(removeFromBookshelf);

const statusKey = ["bookshelf-status", 1, "tok"] as const;

function wrapperFor(queryClient: QueryClient) {
  return function Wrapper({ children }: { children: ReactNode }) {
    return (
      <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
    );
  };
}

function createClient(initial: boolean) {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  queryClient.setQueryData(statusKey, { in_bookshelf: initial });
  return queryClient;
}

afterEach(() => {
  addMock.mockReset();
  removeMock.mockReset();
});

describe("useBookshelfToggle optimistic state", () => {
  it("paints the predicted state before the server responds", async () => {
    let resolveAdd: (value: {
      success: boolean;
      in_bookshelf: boolean;
    }) => void = () => {};
    addMock.mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveAdd = resolve;
        }),
    );
    const queryClient = createClient(false);
    const { result } = renderHook(() => useBookshelfToggle(1, "tok"), {
      wrapper: wrapperFor(queryClient),
    });

    act(() => result.current.add.mutate());

    await waitFor(() =>
      expect(
        queryClient.getQueryData<{ in_bookshelf: boolean }>(statusKey)
          ?.in_bookshelf,
      ).toBe(true),
    );

    await act(async () => {
      resolveAdd({ success: true, in_bookshelf: true });
      await Promise.resolve();
    });
    expect(
      queryClient.getQueryData<{ in_bookshelf: boolean }>(statusKey)
        ?.in_bookshelf,
    ).toBe(true);
  });

  it("reverts immediately when the server disagrees with the prediction", async () => {
    let resolveAdd: (value: {
      success: boolean;
      in_bookshelf: boolean;
    }) => void = () => {};
    addMock.mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveAdd = resolve;
        }),
    );
    const queryClient = createClient(false);
    const { result } = renderHook(() => useBookshelfToggle(1, "tok"), {
      wrapper: wrapperFor(queryClient),
    });

    act(() => result.current.add.mutate());
    await waitFor(() =>
      expect(
        queryClient.getQueryData<{ in_bookshelf: boolean }>(statusKey)
          ?.in_bookshelf,
      ).toBe(true),
    );

    await act(async () => {
      resolveAdd({ success: true, in_bookshelf: false });
      await Promise.resolve();
    });

    await waitFor(() =>
      expect(
        queryClient.getQueryData<{ in_bookshelf: boolean }>(statusKey)
          ?.in_bookshelf,
      ).toBe(false),
    );
  });

  it("rolls back to the previous state when the request fails", async () => {
    let rejectRemove: (error: Error) => void = () => {};
    removeMock.mockImplementation(
      () =>
        new Promise((_resolve, reject) => {
          rejectRemove = reject;
        }),
    );
    const queryClient = createClient(true);
    const { result } = renderHook(() => useBookshelfToggle(1, "tok"), {
      wrapper: wrapperFor(queryClient),
    });

    act(() => result.current.remove.mutate());
    await waitFor(() =>
      expect(
        queryClient.getQueryData<{ in_bookshelf: boolean }>(statusKey)
          ?.in_bookshelf,
      ).toBe(false),
    );

    await act(async () => {
      rejectRemove(new Error("network down"));
      await Promise.resolve();
    });

    await waitFor(() =>
      expect(
        queryClient.getQueryData<{ in_bookshelf: boolean }>(statusKey)
          ?.in_bookshelf,
      ).toBe(true),
    );
  });
});
