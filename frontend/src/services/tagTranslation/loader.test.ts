// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { loadViaJsonp } from "./loader";

const CALLBACK_NAME = "load_ehtagtranslation_db_text";
const globalObj = window as unknown as Record<string, unknown>;

function latestScript(): HTMLScriptElement {
  const scripts = document.head.querySelectorAll("script");
  return scripts[scripts.length - 1];
}

describe("loadViaJsonp", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    delete globalObj[CALLBACK_NAME];
  });

  afterEach(() => {
    vi.useRealTimers();
    delete globalObj[CALLBACK_NAME];
    document.head.querySelectorAll("script").forEach((script) => script.remove());
  });

  it("times out stalled scripts, removes them and restores the callback", async () => {
    const previous = vi.fn();
    globalObj[CALLBACK_NAME] = previous;
    const pending = loadViaJsonp("https://example.test/db.js");
    const script = latestScript();
    const assertion = expect(pending).rejects.toThrow("timed out");

    expect(script.isConnected).toBe(true);
    await vi.advanceTimersByTimeAsync(15_000);
    await assertion;

    expect(script.isConnected).toBe(false);
    expect(globalObj[CALLBACK_NAME]).toBe(previous);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("cleans up on success and ignores a late error", async () => {
    const pending = loadViaJsonp("https://example.test/db.js");
    const script = latestScript();
    (globalObj[CALLBACK_NAME] as (data: unknown) => void)({ version: 1 });

    await expect(pending).resolves.toEqual({ version: 1 });
    expect(script.isConnected).toBe(false);
    expect(globalObj[CALLBACK_NAME]).toBeUndefined();
    expect(vi.getTimerCount()).toBe(0);

    script.onerror?.(new Event("error"));
    await vi.advanceTimersByTimeAsync(15_000);
  });

  it("allows a retry after failure", async () => {
    const first = loadViaJsonp("https://example.test/db.js");
    latestScript().onerror?.(new Event("error"));
    await expect(first).rejects.toThrow("Failed to load");

    const second = loadViaJsonp("https://example.test/db.js");
    (globalObj[CALLBACK_NAME] as (data: unknown) => void)({ version: 2 });
    await expect(second).resolves.toEqual({ version: 2 });
  });

  it("pins a configured remote script with SRI", () => {
    const pending = loadViaJsonp("https://example.test/db.js", {
      integrity: "sha384-abc",
    });
    const script = latestScript();
    expect(script.integrity).toBe("sha384-abc");
    expect(script.crossOrigin).toBe("anonymous");
    (globalObj[CALLBACK_NAME] as (data: unknown) => void)({ version: 3 });
    return expect(pending).resolves.toEqual({ version: 3 });
  });
});
