// @vitest-environment jsdom
import { fireEvent, render, screen } from "@testing-library/react";
import { MemoryRouter, Routes, Route, useNavigate } from "react-router";
import { describe, expect, it, vi } from "vitest";
import { NavigationProvider } from "../context/NavigationContext";
import { SearchPage } from "./SearchPage";

vi.mock("../hooks/gallery/useSearch", () => ({
  useSearch: () => ({
    data: {
      pages: [
        {
          total: 0,
          total_pages: 0,
          page: 0,
          page_size: 0,
          results: [],
          nav: {
            prev: "",
            next: "",
            min_date: "",
            max_date: "",
            range_min: 0,
            range_max: 0,
            range_span: 0,
          },
        },
      ],
    },
    isLoading: false,
    error: null,
    refetch: vi.fn(),
    hasNextPage: false,
    isFetchingNextPage: false,
    isFetchNextPageError: false,
    fetchNextPage: vi.fn(),
  }),
}));

vi.mock("../components/search/TagFilterInput", () => ({
  TagFilterInput: () => null,
}));

vi.mock("../components/common/JumpSeekPanel", () => ({
  JumpSeekPanel: () => null,
}));

function NavProbe() {
  const navigate = useNavigate();
  return (
    <div>
      <button
        type="button"
        onClick={() =>
          navigate("/search?q=second&categories=doujinshi&min_pages=10")
        }
      >
        go-second
      </button>
      <button type="button" onClick={() => navigate(-1)}>
        go-back
      </button>
    </div>
  );
}

describe("SearchPage URL state", () => {
  it("re-syncs editable filters after navigation and browser back", () => {
    render(
      <NavigationProvider>
        <MemoryRouter initialEntries={["/search?q=first&min_pages=5"]}>
          <Routes>
            <Route
              path="/search"
              element={
                <>
                  <SearchPage />
                  <NavProbe />
                </>
              }
            />
          </Routes>
        </MemoryRouter>
      </NavigationProvider>,
    );

    const searchInput = screen.getByLabelText("搜索 Gallery") as HTMLInputElement;
    expect(searchInput.value).toBe("first");

    fireEvent.click(screen.getByText("高级搜索"));
    const minPages = screen.getByLabelText("最小页数") as HTMLInputElement;
    expect(minPages.value).toBe("5");

    fireEvent.click(screen.getByText("go-second"));
    expect(searchInput.value).toBe("second");
    expect(minPages.value).toBe("10");

    fireEvent.click(screen.getByText("go-back"));
    expect(searchInput.value).toBe("first");
    expect(minPages.value).toBe("5");
  });
});
