import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  PENDING_MEDIA_PREVIEW_CONFIG,
  isMediaItemVisible,
  shouldAutoFetchExternalPreview,
  shouldShowInviteAvatars,
  type MediaPreviewConfigSnapshot,
} from "../utils/mediaPreviewConfig";

interface MediaPreviewContextValue {
  config: MediaPreviewConfigSnapshot;
  getOverride: (itemKey: string) => boolean | undefined;
  setOverride: (itemKey: string, visible: boolean) => void;
  isMediaVisible: (roomId: string | undefined, joinRule: string | null | undefined, itemKey: string) => boolean;
  isExternalPreviewAllowed: (
    roomId: string | undefined,
    joinRule: string | null | undefined,
    isEncryptedRoom: boolean | undefined,
    itemKey: string,
  ) => boolean;
  canShowInviteAvatar: (roomId?: string | null) => boolean;
}

const DEFAULT_VALUE: MediaPreviewContextValue = {
  config: PENDING_MEDIA_PREVIEW_CONFIG,
  getOverride: () => undefined,
  setOverride: () => {},
  isMediaVisible: () => false,
  isExternalPreviewAllowed: () => false,
  canShowInviteAvatar: () => false,
};

export const MediaPreviewContext = createContext<MediaPreviewContextValue>(DEFAULT_VALUE);

export function MediaPreviewProvider({
  userId,
  children,
}: {
  userId: string;
  children: ReactNode;
}) {
  const [config, setConfig] = useState<MediaPreviewConfigSnapshot>(PENDING_MEDIA_PREVIEW_CONFIG);
  const [overrides, setOverrides] = useState<Map<string, boolean>>(() => new Map());

  useEffect(() => {
    let active = true;
    let revision = 0;
    let retry: number | undefined;
    let unlisten: (() => void) | undefined;
    setConfig(PENDING_MEDIA_PREVIEW_CONFIG);
    setOverrides(new Map());

    async function refresh() {
      const request = ++revision;
      const next = await invoke<MediaPreviewConfigSnapshot>("get_media_preview_config").catch(() => null);
      if (!active || request !== revision) return;
      setConfig(next ?? PENDING_MEDIA_PREVIEW_CONFIG);
      if (!next) retry = window.setTimeout(refresh, 10_000);
    }

    // Subscribe before reading so a slow startup snapshot can't undo a sync update.
    async function subscribe() {
      try {
        const stop = await listen<MediaPreviewConfigSnapshot | null>(
          "media-preview-config-changed",
          ({ payload }) => {
            if (!active) return;
            ++revision;
            window.clearTimeout(retry);
            setConfig(payload ?? PENDING_MEDIA_PREVIEW_CONFIG);
            if (!payload) void refresh();
          },
        );
        if (!active) return stop();
        unlisten = stop;
        if (revision === 0) void refresh();
      } catch {
        if (active) retry = window.setTimeout(subscribe, 10_000);
      }
    }

    void subscribe();
    return () => {
      active = false;
      window.clearTimeout(retry);
      unlisten?.();
    };
  }, [userId]);

  const getOverride = useCallback(
    (itemKey: string) => overrides.get(itemKey),
    [overrides],
  );

  const setOverride = useCallback((itemKey: string, visible: boolean) => {
    setOverrides((prev) => {
      if (prev.get(itemKey) === visible) return prev;
      const next = new Map(prev);
      next.set(itemKey, visible);
      return next;
    });
  }, []);

  const isMediaVisible = useCallback(
    (roomId: string | undefined, joinRule: string | null | undefined, itemKey: string) =>
      isMediaItemVisible({
        snapshot: config,
        roomId,
        joinRule,
        override: overrides.get(itemKey),
      }),
    [config, overrides],
  );

  const isExternalPreviewAllowed = useCallback(
    (
      roomId: string | undefined,
      joinRule: string | null | undefined,
      isEncryptedRoom: boolean | undefined,
      itemKey: string,
    ) =>
      shouldAutoFetchExternalPreview({
        snapshot: config,
        roomId,
        joinRule,
        isEncryptedRoom,
        override: overrides.get(itemKey),
      }),
    [config, overrides],
  );

  const canShowInviteAvatar = useCallback(
    (roomId?: string | null) => shouldShowInviteAvatars(config, roomId),
    [config],
  );

  const value = useMemo<MediaPreviewContextValue>(
    () => ({
      config,
      getOverride,
      setOverride,
      isMediaVisible,
      isExternalPreviewAllowed,
      canShowInviteAvatar,
    }),
    [
      config,
      getOverride,
      setOverride,
      isMediaVisible,
      isExternalPreviewAllowed,
      canShowInviteAvatar,
    ],
  );

  return (
    <MediaPreviewContext.Provider value={value}>
      {children}
    </MediaPreviewContext.Provider>
  );
}

interface RoomMediaScopeValue {
  roomId?: string;
  joinRule?: string | null;
  isEncrypted?: boolean;
}

const RoomMediaScopeContext = createContext<RoomMediaScopeValue>({});

export function RoomMediaScope({
  roomId,
  joinRule,
  isEncrypted,
  children,
}: RoomMediaScopeValue & { children: ReactNode }) {
  const value = useMemo(
    () => ({ roomId, joinRule, isEncrypted }),
    [roomId, joinRule, isEncrypted],
  );
  return (
    <RoomMediaScopeContext.Provider value={value}>
      {children}
    </RoomMediaScopeContext.Provider>
  );
}

export function useRoomMediaScope(): RoomMediaScopeValue {
  return useContext(RoomMediaScopeContext);
}

export function useMediaPreviewConfig(): MediaPreviewContextValue {
  return useContext(MediaPreviewContext);
}
