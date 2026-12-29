export type RestoreWait = {
  delayMs: number | null;
  resume: (retry: boolean) => void;
};

// After the last delay, wait for an explicit choice or an online event.
const delays = [1000, 2000, 4000, 8000, 16000];

export async function restoreSession(
  restore: () => Promise<string>,
  onWait: (wait: RestoreWait) => void,
): Promise<string | null> {
  for (let attempt = 0; ; attempt++) {
    try {
      return await restore();
    } catch (error) {
      if (error !== "PAX_RESTORE_UNAVAILABLE") throw error;
    }
    const retry = await new Promise<boolean>(resume => {
      onWait({ delayMs: delays[attempt] ?? null, resume });
    });
    if (!retry) return null;
  }
}
