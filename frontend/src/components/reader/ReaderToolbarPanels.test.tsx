// @vitest-environment jsdom
import { describe, expect, it } from "vitest";
import { fireEvent, render } from "@testing-library/react";
import { ReaderPageList } from "./ReaderToolbarPanels";

describe("ReaderPageList", () => {
  it("renders one thumbnail per page", () => {
    const { container } = render(
      <ReaderPageList
        id={1}
        token="tok"
        total={3}
        currentPage={0}
        onGoToPage={() => {}}
      />,
    );
    expect(container.querySelectorAll(".reader-page-list-item")).toHaveLength(3);
  });

  it("renders the loading shimmer as a block element so it fills the tile", () => {
    // `.skeleton-shimmer` is `position: relative`, which does not blockify an
    // inline <span>. A <span> here would ignore `h-full w-full` and collapse
    // the placeholder to nothing (no visible "loading" state). The shimmer
    // must be a block-level <div>, matching the gallery grid.
    const { container } = render(
      <ReaderPageList
        id={1}
        token="tok"
        total={3}
        currentPage={0}
        onGoToPage={() => {}}
      />,
    );
    const shimmers = container.querySelectorAll(
      ".reader-page-list-item .skeleton-shimmer",
    );
    expect(shimmers).toHaveLength(3);
    for (const shimmer of shimmers) {
      expect(shimmer.tagName).toBe("DIV");
    }
  });

  it("loads more pages as the list scrolls instead of paging in windows", () => {
    const { container, queryByText } = render(
      <ReaderPageList
        id={1}
        token="tok"
        total={250}
        currentPage={0}
        onGoToPage={() => {}}
      />,
    );
    const list = container.querySelector<HTMLElement>(".reader-page-list")!;
    Object.defineProperty(list, "clientHeight", {
      configurable: true,
      value: 500,
    });
    Object.defineProperty(list, "scrollHeight", {
      configurable: true,
      value: 1000,
    });

    expect(container.querySelectorAll(".reader-page-list-item")).toHaveLength(
      100,
    );
    expect(queryByText("上一组")).toBeNull();
    expect(queryByText("下一组")).toBeNull();

    list.scrollTop = 600;
    fireEvent.scroll(list);
    expect(container.querySelectorAll(".reader-page-list-item")).toHaveLength(
      200,
    );

    list.scrollTop = 600;
    fireEvent.scroll(list);
    expect(container.querySelectorAll(".reader-page-list-item")).toHaveLength(
      250,
    );
  });

  it("starts around a deep current page and prepends earlier pages on scroll up", () => {
    const { container, getByRole, queryByRole } = render(
      <ReaderPageList
        id={1}
        token="tok"
        total={250}
        currentPage={220}
        onGoToPage={() => {}}
      />,
    );
    const list = container.querySelector<HTMLElement>(".reader-page-list")!;
    Object.defineProperty(list, "clientHeight", {
      configurable: true,
      value: 500,
    });
    Object.defineProperty(list, "scrollHeight", {
      configurable: true,
      get: () =>
        list.querySelectorAll(".reader-page-list-item").length * 10,
    });

    expect(container.querySelectorAll(".reader-page-list-item")).toHaveLength(
      100,
    );
    expect(getByRole("button", { name: "第 151 页" })).toBeTruthy();
    expect(queryByRole("button", { name: "第 51 页" })).toBeNull();

    list.scrollTop = 0;
    fireEvent.scroll(list);
    expect(container.querySelectorAll(".reader-page-list-item")).toHaveLength(
      200,
    );
    expect(getByRole("button", { name: "第 51 页" })).toBeTruthy();
    // Scroll anchoring keeps the view on the pages that were already mounted.
    expect(list.scrollTop).toBe(1000);

    list.scrollTop = 0;
    fireEvent.scroll(list);
    expect(container.querySelectorAll(".reader-page-list-item")).toHaveLength(
      250,
    );
    expect(getByRole("button", { name: "第 1 页" })).toBeTruthy();
  });
});
