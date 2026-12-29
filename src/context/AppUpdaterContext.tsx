import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { getVersion } from "@tauri-apps/api/app";
import { Channel, invoke } from "@tauri-apps/api/core";
import type { Update } from "@tauri-apps/plugin-updater";
import { useTheme } from "../theme/ThemeContext";

export type UpdateStatus =
  | "idle"
  | "checking"
  | "up-to-date"
  | "available"
  | "downloading"
  | "installing"
  | "ready"
  | "error";

export interface AppUpdaterState {
  supported: boolean;
  currentVersion: string | null;
  status: UpdateStatus;
  availableVersion: string | null;
  releaseNotes: string | null;
  progress: number | null;
  error: string | null;
  checkForUpdates: (options?: { silent?: boolean }) => Promise<void>;
  downloadAndInstall: () => Promise<void>;
  relaunchApp: () => Promise<void>;
}

const AppUpdaterContext = createContext<AppUpdaterState | null>(null);

const STARTUP_CHECK_DELAY_MS = 4_000;
const PERIODIC_CHECK_INTERVAL_MS = 4 * 60 * 60 * 1_000;

function isMobileUserAgent(): boolean {
  if (typeof navigator === "undefined") return false;
  return /Android|iPhone|iPad|iPod/i.test(navigator.userAgent);
}

function formatError(err: unknown): string {
  if (err instanceof Error && err.message) return err.message;
  if (typeof err === "string" && err.trim()) return err;
  return "Unable to check for updates right now.";
}

export function AppUpdaterProvider({ children }: { children: ReactNode }) {
  const { palette } = useTheme();
  const windows = typeof navigator !== "undefined" && navigator.userAgent.includes("Windows");
  const [supported, setSupported] = useState(false);
  const [currentVersion, setCurrentVersion] = useState<string | null>(null);
  const [status, setStatus] = useState<UpdateStatus>("idle");
  const [availableVersion, setAvailableVersion] = useState<string | null>(null);
  const [releaseNotes, setReleaseNotes] = useState<string | null>(null);
  const [progress, setProgress] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);

  const pendingUpdateRef = useRef<Update | null>(null);
  const busyRef = useRef(false);

  const releasePendingUpdate = useCallback(async () => {
    const existing = pendingUpdateRef.current;
    pendingUpdateRef.current = null;
    if (existing) {
      try {
        await existing.close();
      } catch {
        // Ignore cleanup errors on already-closed resources.
      }
    }
  }, []);

  useEffect(() => {
    return () => {
      void releasePendingUpdate();
    };
  }, [releasePendingUpdate]);

  const checkForUpdates = useCallback(
    async (options?: { silent?: boolean }) => {
      const silent = options?.silent ?? false;
      if (busyRef.current) return;
      busyRef.current = true;
      if (!silent) {
        setStatus("checking");
        setError(null);
      }

      try {
        const { check } = await import("@tauri-apps/plugin-updater");
        const update = await check();
        await releasePendingUpdate();

        if (update) {
          pendingUpdateRef.current = update;
          setAvailableVersion(update.version);
          setReleaseNotes(update.body?.trim() ? update.body.trim() : null);
          setProgress(null);
          setError(null);
          setStatus("available");
        } else {
          setAvailableVersion(null);
          setReleaseNotes(null);
          setProgress(null);
          setError(null);
          setStatus(silent ? "idle" : "up-to-date");
        }
      } catch (err) {
        if (silent) {
          console.warn("[updater] Background update check failed:", err);
        } else {
          setError(formatError(err));
          setStatus("error");
        }
      } finally {
        busyRef.current = false;
      }
    },
    [releasePendingUpdate],
  );

  useEffect(() => {
    let cancelled = false;
    let startupTimer: number | undefined;
    let periodicTimer: number | undefined;

    (async () => {
      try {
        const version = await getVersion();
        if (cancelled) return;
        setCurrentVersion(version);
        if (isMobileUserAgent()) {
          setSupported(false);
          return;
        }
        setSupported(true);
        if (windows) {
          // Dismiss the independent updater only after the new UI has mounted.
          void invoke("windows_update_ready").catch((err) =>
            console.warn("[updater] Could not confirm startup:", err),
          );
        }

        if (!import.meta.env.DEV) {
          startupTimer = window.setTimeout(() => {
            if (!cancelled) {
              void checkForUpdates({ silent: true });
            }
          }, STARTUP_CHECK_DELAY_MS);
          periodicTimer = window.setInterval(() => {
            if (!cancelled) {
              void checkForUpdates({ silent: true });
            }
          }, PERIODIC_CHECK_INTERVAL_MS);
        }
      } catch {
        if (!cancelled) {
          setSupported(false);
        }
      }
    })();

    return () => {
      cancelled = true;
      if (startupTimer !== undefined) {
        window.clearTimeout(startupTimer);
      }
      if (periodicTimer !== undefined) {
        window.clearInterval(periodicTimer);
      }
    };
  }, [checkForUpdates, windows]);

  const relaunchApp = useCallback(async () => {
    try {
      const { relaunch } = await import("@tauri-apps/plugin-process");
      await relaunch();
    } catch (err) {
      setError(formatError(err));
      setStatus("error");
    }
  }, []);

  const downloadAndInstall = useCallback(async () => {
    const update = pendingUpdateRef.current;
    if (!update || busyRef.current) return;

    busyRef.current = true;
    setError(null);
    setProgress(0);
    setStatus("downloading");

    let contentLength = 0;
    let downloaded = 0;

    try {
      if (windows) {
        const progress = new Channel<number | null>();
        progress.onmessage = (percent) => {
          setProgress(percent);
          if (percent === 100) setStatus("installing");
        };
        await invoke("install_windows_update", { rid: update.rid, palette, progress });
        // The helper owns installation and restart from here.
        return;
      }

      await update.downloadAndInstall((event) => {
        if (event.event === "Started") {
          contentLength = event.data.contentLength ?? 0;
          downloaded = 0;
          setProgress(contentLength > 0 ? 0 : null);
        } else if (event.event === "Progress") {
          downloaded += event.data.chunkLength;
          if (contentLength > 0) {
            setProgress(Math.min(100, Math.round((downloaded / contentLength) * 100)));
          }
        } else if (event.event === "Finished") {
          setProgress(100);
          setStatus("installing");
        }
      });

      pendingUpdateRef.current = null;
      setStatus("ready");
      await relaunchApp();
    } catch (err) {
      setError(formatError(err));
      setStatus("error");
    } finally {
      busyRef.current = false;
    }
  }, [palette, relaunchApp, windows]);

  const value = useMemo<AppUpdaterState>(
    () => ({
      supported,
      currentVersion,
      status,
      availableVersion,
      releaseNotes,
      progress,
      error,
      checkForUpdates,
      downloadAndInstall,
      relaunchApp,
    }),
    [
      supported,
      currentVersion,
      status,
      availableVersion,
      releaseNotes,
      progress,
      error,
      checkForUpdates,
      downloadAndInstall,
      relaunchApp,
    ],
  );

  return (
    <AppUpdaterContext.Provider value={value}>
      {children}
    </AppUpdaterContext.Provider>
  );
}

export function useAppUpdater(): AppUpdaterState {
  const ctx = useContext(AppUpdaterContext);
  if (!ctx) {
    throw new Error("useAppUpdater must be used inside AppUpdaterProvider");
  }
  return ctx;
}
