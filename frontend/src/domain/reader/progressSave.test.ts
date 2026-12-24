import { describe, expect, it, vi } from "vitest";
import { trackProgressSave, whenProgressSavesSettled } from "./progressSave";

function macrotask(): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, 0);
  });
}

describe("whenProgressSavesSettled", () => {
  it("resolves immediately when no save is pending", async () => {
    await expect(whenProgressSavesSettled()).resolves.toBeUndefined();
  });

  it("waits until the pending save settles", async () => {
    let finish!: () => void;
    trackProgressSave(
      new Promise<void>((resolve) => {
        finish = resolve;
      }),
    );

    let settled = false;
    const waiting = whenProgressSavesSettled().then(() => {
      settled = true;
    });

    await macrotask();
    expect(settled).toBe(false);

    finish();
    await waiting;
    expect(settled).toBe(true);
  });

  it("keeps waiting when a new save starts while waiting", async () => {
    let finishFirst!: () => void;
    trackProgressSave(
      new Promise<void>((resolve) => {
        finishFirst = resolve;
      }),
    );

    let settled = false;
    const waiting = whenProgressSavesSettled().then(() => {
      settled = true;
    });

    let finishSecond!: () => void;
    trackProgressSave(
      new Promise<void>((resolve) => {
        finishSecond = resolve;
      }),
    );

    finishFirst();
    await macrotask();
    expect(settled).toBe(false);

    finishSecond();
    await waiting;
    expect(settled).toBe(true);
  });

  it("clears the timeout after an early save", async () => {
    vi.useFakeTimers();
    try {
      let finish!: () => void;
      trackProgressSave(new Promise<void>((resolve) => { finish = resolve; }));
      const waiting = whenProgressSavesSettled();
      expect(vi.getTimerCount()).toBe(1);
      finish();
      await waiting;
      expect(vi.getTimerCount()).toBe(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it("still resolves at the five-second deadline", async () => {
    vi.useFakeTimers();
    try {
      let finish!: () => void;
      trackProgressSave(new Promise<void>((resolve) => { finish = resolve; }));
      const waiting = whenProgressSavesSettled();
      await vi.advanceTimersByTimeAsync(4_999);
      expect(vi.getTimerCount()).toBe(1);
      await vi.advanceTimersByTimeAsync(1);
      await expect(waiting).resolves.toBeUndefined();
      expect(vi.getTimerCount()).toBe(0);
      // The deadline bounds the wait, not the underlying save. Settle it so
      // this test cannot leave an unresolved promise in the shared pending set.
      finish();
      await vi.advanceTimersByTimeAsync(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it("settles even when a save rejects", async () => {
    let fail!: (error: Error) => void;
    trackProgressSave(
      new Promise<never>((_resolve, reject) => {
        fail = reject;
      }),
    );

    const waiting = whenProgressSavesSettled();
    fail(new Error("network down"));
    await expect(waiting).resolves.toBeUndefined();
  });
});
