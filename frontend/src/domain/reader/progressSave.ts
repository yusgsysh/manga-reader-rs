const pendingSaves = new Set<Promise<unknown>>();

const MAX_SETTLE_WAIT_MS = 5_000;

export function trackProgressSave(save: Promise<unknown>): void {
  pendingSaves.add(save);
  const settle = () => {
    pendingSaves.delete(save);
  };
  save.then(settle, settle);
}

export function whenProgressSavesSettled(): Promise<void> {
  if (pendingSaves.size === 0) return Promise.resolve();

  const waitForPending = async (): Promise<void> => {
    while (pendingSaves.size > 0) {
      await Promise.allSettled([...pendingSaves]);
    }
  };

  return new Promise<void>((resolve) => {
    let finished = false;
    const finish = () => {
      if (finished) return;
      finished = true;
      clearTimeout(timer);
      resolve();
    };
    const timer = setTimeout(finish, MAX_SETTLE_WAIT_MS);
    void waitForPending().then(finish);
  });
}
