// @vitest-environment jsdom
import { createRef } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { VerticalReader, type VerticalReaderHandle } from "./VerticalReader";

const PAGE_HEIGHT = 1000;
const VIEW_HEIGHT = 800;

const URLS = new Map(
  [0, 1, 2, 3, 4].map((index) => [index, `https://e.org/s/${index}`]),
);

function installLayoutMocks() {
  vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(
    function (this: HTMLElement) {
      return this.hasAttribute("data-strip-page") ? PAGE_HEIGHT : 0;
    },
  );
  vi.spyOn(HTMLElement.prototype, "offsetTop", "get").mockImplementation(
    function (this: HTMLElement) {
      if (!this.hasAttribute("data-strip-page")) return 0;
      return Number(this.getAttribute("data-strip-page")) * PAGE_HEIGHT;
    },
  );
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockImplementation(
    function (this: HTMLElement) {
      return this.classList.contains("reader-strip") ? VIEW_HEIGHT : 0;
    },
  );
  vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockImplementation(
    function (this: HTMLElement) {
      if (!this.classList.contains("reader-strip")) return 0;
      return this.querySelectorAll("[data-strip-page]").length * PAGE_HEIGHT;
    },
  );
}

function renderReader(
  overrides: {
    initialPage?: number;
    pageUrls?: ReadonlyMap<number, string>;
    streamEnded?: boolean;
    overlayVisible?: boolean;
  } = {},
) {
  const onPageChange = vi.fn();
  const onOverlayChange = vi.fn();
  const ref = createRef<VerticalReaderHandle>();
  const view = render(
    <VerticalReader
      ref={ref}
      title="Strip"
      total={5}
      pageUrls={overrides.pageUrls ?? URLS}
      streamEnded={overrides.streamEnded ?? true}
      initialPage={overrides.initialPage ?? 0}
      dark={false}
      overlayVisible={overrides.overlayVisible ?? false}
      onPageChange={onPageChange}
      onOverlayChange={onOverlayChange}
    />,
  );
  const container = view.container.querySelector<HTMLElement>(
    ".reader-strip",
  )!;
  return {
    ...view,
    root: view.container,
    ref,
    container,
    onPageChange,
    onOverlayChange,
  };
}

function mountedImagePages(container: HTMLElement): number[] {
  return [...container.querySelectorAll<HTMLImageElement>("img")].map((img) => {
    const wrapper = img.closest<HTMLElement>("[data-strip-page]")!;
    return Number(wrapper.dataset.stripPage);
  });
}

beforeEach(() => {
  installLayoutMocks();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("VerticalReader", () => {
  it("renders one gapless slot per page and only mounts nearby images", () => {
    const { container } = renderReader();
    const pages = container.querySelectorAll("[data-strip-page]");
    expect(pages).toHaveLength(5);
    expect(container.querySelector(".flex.flex-col")).toBeTruthy();
    // Overscan is two viewport heights (1600px): pages 0..2.
    expect(mountedImagePages(container)).toEqual([0, 1, 2]);
    const first = pages[0] as HTMLElement;
    expect(first.querySelector("img")?.getAttribute("src")).toContain(
      "/api/image-cache/page?url=",
    );
    expect(first.querySelector("img")?.getAttribute("src")).toContain(
      encodeURIComponent("https://e.org/s/0"),
    );
  });

  it("scrolls through pages lazily and reports the current page", () => {
    const { container, onPageChange } = renderReader();

    container.scrollTop = 3000;
    fireEvent.scroll(container);

    expect(onPageChange).toHaveBeenCalledWith({ pageIndex: 3 });
    expect(mountedImagePages(container)).toEqual([1, 2, 3, 4]);

    container.scrollTop = 0;
    fireEvent.scroll(container);
    expect(onPageChange).toHaveBeenLastCalledWith({ pageIndex: 0 });
    expect(mountedImagePages(container)).toEqual([0, 1, 2]);
  });

  it("opens at the requested page and jumps imperatively", () => {
    const { container, ref, onPageChange } = renderReader({ initialPage: 3 });

    expect(container.scrollTop).toBe(3000);
    expect(mountedImagePages(container)).toEqual([1, 2, 3, 4]);
    expect(onPageChange).not.toHaveBeenCalled();

    act(() => {
      ref.current?.goToPage(1);
    });
    expect(container.scrollTop).toBe(1000);
    expect(onPageChange).toHaveBeenCalledWith({ pageIndex: 1 });
  });

  it("shows a missing-page error for URLs absent after the stream ended", () => {
    const { container } = renderReader({
      pageUrls: new Map([[0, "https://e.org/s/0"]]),
      streamEnded: true,
    });
    const pages = container.querySelectorAll("[data-strip-page]");
    expect(pages[0].querySelector("img")).toBeTruthy();
    expect(pages[1].textContent).toContain("第 2 页加载失败");
    expect(pages[2].textContent).toContain("第 3 页加载失败");
  });

  it("retries a failed page image", () => {
    const { container } = renderReader();
    const firstPage = container.querySelector<HTMLElement>(
      '[data-strip-page="0"]',
    )!;
    const image = firstPage.querySelector("img")!;

    fireEvent.error(image);
    expect(firstPage.textContent).toContain("第 1 页加载失败");
    expect(firstPage.querySelector("img")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "重试" }));
    expect(firstPage.textContent).not.toContain("第 1 页加载失败");
    expect(firstPage.querySelector("img")).toBeTruthy();
  });

  it("records the natural aspect ratio once an image loads", () => {
    const { container } = renderReader();
    const firstPage = container.querySelector<HTMLElement>(
      '[data-strip-page="0"]',
    )!;
    const image = firstPage.querySelector("img")!;
    Object.defineProperty(image, "naturalWidth", { configurable: true, value: 800 });
    Object.defineProperty(image, "naturalHeight", { configurable: true, value: 1600 });

    fireEvent.load(image);

    expect(Number.parseFloat(firstPage.style.aspectRatio)).toBe(0.5);
  });

  it("supports keyboard scrolling and overlay control", () => {
    const { container, ref, onOverlayChange } = renderReader();
    expect(onOverlayChange).toHaveBeenCalledWith({ visible: true });

    fireEvent.keyDown(window, { key: "ArrowDown" });
    expect(container.scrollTop).toBe(120);

    act(() => {
      ref.current?.setOverlayVisible(false);
    });
    expect(onOverlayChange).toHaveBeenLastCalledWith({ visible: false });
  });

  it("toggles the overlay on click but not when clicking the dock or buttons", () => {
    const visible = renderReader({ overlayVisible: true });
    visible.onOverlayChange.mockClear();

    const page = visible.container.querySelector<HTMLElement>(
      '[data-strip-page="0"]',
    )!;
    fireEvent.click(page);
    expect(visible.onOverlayChange).toHaveBeenCalledWith({ visible: false });

    cleanup();

    const hidden = renderReader({ overlayVisible: false });
    hidden.onOverlayChange.mockClear();
    fireEvent.click(
      hidden.container.querySelector<HTMLElement>('[data-strip-page="0"]')!,
    );
    expect(hidden.onOverlayChange).toHaveBeenCalledWith({ visible: true });

    hidden.onOverlayChange.mockClear();
    fireEvent.click(
      hidden.root.querySelector<HTMLElement>(".comimi-controls-bg")!,
    );
    expect(hidden.onOverlayChange).not.toHaveBeenCalled();
  });

  it("shows the progress dock and seeks by page", () => {
    const { container, root, onPageChange } = renderReader({
      overlayVisible: true,
    });
    const dock = root.querySelector<HTMLElement>(".reader-dock")!;
    expect(dock.getAttribute("data-overlay")).toBe("true");
    expect(root.querySelector(".comimi-seek-current")?.textContent).toBe("1");
    expect(root.querySelector(".comimi-seek-total")?.textContent).toContain(
      "/ 5",
    );

    container.scrollTop = 3000;
    fireEvent.scroll(container);
    expect(root.querySelector(".comimi-seek-current")?.textContent).toBe("4");
    expect(
      dock.querySelector<HTMLElement>(".comimi-seek-fill")?.style.width,
    ).toBe("75%");

    const input = root.querySelector<HTMLInputElement>(".comimi-seek-input")!;
    fireEvent.change(input, { target: { value: "1" } });
    expect(container.scrollTop).toBe(1000);
    expect(onPageChange).toHaveBeenLastCalledWith({ pageIndex: 1 });
    expect(root.querySelector(".comimi-seek-current")?.textContent).toBe("2");
  });
});
