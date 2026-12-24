// @vitest-environment jsdom
import { describe, expect, it } from "vitest";
import {
  createThumbnailQueue,
  isPageThumbnailURL,
  loadThumbnails,
  THUMBNAIL_CONCURRENCY,
} from "./thumbnails";

describe("isPageThumbnailURL", () => {
  it("matches the cached page thumbnail endpoint", () => {
    expect(
      isPageThumbnailURL(
        "http://localhost:8080/api/image-cache/page-thumbnail?url=x&x=0&y=0&w=4&h=4",
      ),
    ).toBe(true);
  });

  it("matches the index-based page thumbnail endpoint", () => {
    expect(
      isPageThumbnailURL(
        "http://localhost:8080/api/image/page-thumbnail?id=1&token=tok&index=0",
      ),
    ).toBe(true);
    expect(
      isPageThumbnailURL(
        "http://localhost:8080/api/image-cache/page-thumbnail?id=1&token=tok&index=0",
      ),
    ).toBe(true);
  });

  it("rejects unrelated image endpoints", () => {
    expect(
      isPageThumbnailURL("http://localhost:8080/api/image-cache/thumbnail?url=x"),
    ).toBe(false);
    expect(
      isPageThumbnailURL("http://localhost:8080/api/image-cache/page?url=x"),
    ).toBe(false);
    expect(isPageThumbnailURL("not a url")).toBe(false);
  });
});

interface FakeImage {
  src: string;
  fire: (type: "load" | "error") => void;
  addEventListener: (type: string, cb: () => void) => void;
  removeEventListener: (type: string, cb: () => void) => void;
}

function fakeImage(): HTMLImageElement & FakeImage {
  const listeners = new Map<string, Set<() => void>>();
  const img = {
    src: "",
    addEventListener(type: string, cb: () => void) {
      const set = listeners.get(type) ?? new Set();
      set.add(cb);
      listeners.set(type, set);
    },
    removeEventListener(type: string, cb: () => void) {
      listeners.get(type)?.delete(cb);
    },
    fire(type: string) {
      [...(listeners.get(type) ?? [])].forEach((cb) => cb());
    },
  };
  return img as unknown as HTMLImageElement & FakeImage;
}

describe("createThumbnailQueue", () => {
  it("defaults to twenty concurrent image loads", () => {
    expect(THUMBNAIL_CONCURRENCY).toBe(20);

    const queue = createThumbnailQueue();
    const imgs = Array.from({ length: 21 }, fakeImage);
    imgs.forEach((img, i) => queue.enqueue({ img, url: `u${i}` }));

    const started = () =>
      imgs.filter((img) => img.src.startsWith("u")).length;
    expect(started()).toBe(20);

    imgs[0].fire("load");
    expect(started()).toBe(21);
    queue.stop();
  });

  it("limits how many images load at once and drains as they finish", () => {
    const queue = createThumbnailQueue(2);
    const imgs = Array.from({ length: 5 }, fakeImage);

    imgs.forEach((img, i) => queue.enqueue({ img, url: `u${i}` }));

    const started = () => imgs.filter((img) => img.src.startsWith("u")).length;
    expect(started()).toBe(2);

    imgs[0].fire("load");
    expect(started()).toBe(3);

    imgs[1].fire("error");
    expect(started()).toBe(4);

    imgs[2].fire("load");
    imgs[3].fire("load");
    expect(started()).toBe(5);

    queue.stop();
  });

  it("stops loading after stop()", () => {
    const queue = createThumbnailQueue(1);
    const first = fakeImage();
    const second = fakeImage();

    queue.enqueue({ img: first, url: "a" });
    expect(first.src).toBe("a");

    queue.stop();
    first.fire("load");

    queue.enqueue({ img: second, url: "b" });
    expect(second.src).toBe("");
  });

  it("drops a waiting item on cancel() so it never loads", () => {
    const queue = createThumbnailQueue(1);
    const first = fakeImage();
    const second = fakeImage();
    const third = fakeImage();

    queue.enqueue({ img: first, url: "a" });
    queue.enqueue({ img: second, url: "b" });
    queue.cancel(second);

    first.fire("load");
    expect(second.src).toBe("");

    queue.enqueue({ img: third, url: "c" });
    expect(third.src).toBe("c");

    queue.stop();
  });

  it("frees an in-flight slot on cancel()", () => {
    const queue = createThumbnailQueue(1);
    const first = fakeImage();
    const second = fakeImage();
    const third = fakeImage();

    queue.enqueue({ img: first, url: "a" });
    queue.enqueue({ img: second, url: "b" });
    expect(first.src).toBe("a");
    expect(second.src).toBe("");

    queue.cancel(first);
    expect(second.src).toBe("b");

    // The cancelled image must no longer release slots it does not hold.
    first.fire("load");
    queue.enqueue({ img: third, url: "c" });
    expect(third.src).toBe("");

    queue.stop();
  });

  it("ignores duplicate enqueues of the same image", () => {
    const queue = createThumbnailQueue(1);
    const img = fakeImage();

    queue.enqueue({ img, url: "a" });
    queue.enqueue({ img, url: "a" });
    expect(img.src).toBe("a");

    queue.stop();
  });

  it("deduplicates large waiting batches without loading extra images", () => {
    const queue = createThumbnailQueue(1);
    const first = fakeImage();
    const img = fakeImage();
    queue.enqueue({ img: first, url: "first" });

    for (let i = 0; i < 1000; i++) {
      queue.enqueue({ img, url: "thumb" });
    }
    first.fire("load");
    expect(img.src).toBe("thumb");

    // Completion removes membership so a later run can adopt the same node.
    img.fire("load");
    queue.enqueue({ img, url: "replacement" });
    expect(img.src).toBe("replacement");
    queue.stop();
  });

  it("allows a cancelled waiting image to be enqueued again", () => {
    const queue = createThumbnailQueue(1);
    const first = fakeImage();
    const img = fakeImage();
    queue.enqueue({ img: first, url: "first" });
    queue.enqueue({ img, url: "cancelled" });
    queue.cancel(img);
    queue.enqueue({ img, url: "retry" });

    first.fire("load");
    expect(img.src).toBe("retry");
    queue.stop();
  });
});

describe("loadThumbnails", () => {
  const thumbURL = (index: number) =>
    `http://localhost:8080/api/image-cache/page-thumbnail?id=1&token=tok&index=${index}`;

  it("leaves the seek-preview thumbnail to load natively", () => {
    const root = document.createElement("div");

    // A page-list thumbnail: intercepted by the queue and flagged as managed.
    const listThumb = document.createElement("div");
    listThumb.className = "reader-page-list-item";
    const listImg = document.createElement("img");
    listImg.src = thumbURL(3);
    listThumb.append(listImg);

    // A seek-preview thumbnail: created on hover by comimi with a direct src.
    const seekPreview = document.createElement("div");
    seekPreview.className = "comimi-seek-preview";
    const seekThumbs = document.createElement("div");
    seekThumbs.className = "comimi-seek-preview-thumbs";
    const seekThumb = document.createElement("div");
    seekThumb.className = "comimi-seek-preview-thumb";
    const seekImg = document.createElement("img");
    seekImg.src = thumbURL(9);
    seekThumb.append(seekImg);
    seekThumbs.append(seekThumb);
    seekPreview.append(seekThumbs);

    root.append(listThumb, seekPreview);
    document.body.append(root);

    // The seek preview must bypass the queue: comimi positions it on hover and
    // a deferred src would leave the preview blank.
    const handle = loadThumbnails(root, { concurrency: 1 });

    expect(listImg.dataset.lazyThumb).toBe("1");
    expect(seekImg.getAttribute("src")).toBe(thumbURL(9));
    expect(seekImg.dataset.lazyThumb).toBeUndefined();

    handle();
    root.remove();
  });
});
