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
  EMPTY_MEDIA_PREVIEW_CONFIG,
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
  refresh: () => Promise<void>;
}

const DEFAULT_VALUE: MediaPreviewContextValue = {
  config: EMPTY_MEDIA_PREVIEW_CONFIG,
  getOverride: () => undefined,
  setOverride: () => {},
  isMediaVisible: (roomId, joinRule) =>
    isMediaItemVisible({ snapshot: EMPTY_MEDIA_PREVIEW_CONFIG, roomId, joinRule }),
  isExternalPreviewAllowed: (roomId, joinRule, isEncryptedRoom) =>
    shouldAutoFetchExternalPreview({
      snapshot: EMPTY_MEDIA_PREVIEW_CONFIG,
      roomId,
      joinRule,
      isEncryptedRoom,
    }),
  canShowInviteAvatar: (roomId) => shouldShowInviteAvatars(EMPTY_MEDIA_PREVIEW_CONFIG, roomId),
  refresh: async () => {},
};

const MediaPreviewContext = createContext<MediaPreviewContextValue>(DEFAULT_VALUE);

export function MediaPreviewProvider({
  userId,
  children,
}: {
  userId: string;
  children: ReactNode;
}) {
  const [config, setConfig] = useState<MediaPreviewConfigSnapshot>(EMPTY_MEDIA_PREVIEW_CONFIG);
  const [overrides, setOverrides] = useState<Map<string, boolean>>(() => new Map());

  const refresh = useCallback(async () => {
    try {
      const next = await invoke<MediaPreviewConfigSnapshot>("get_media_preview_config");
      setConfig(next ?? EMPTY_MEDIA_PREVIEW_CONFIG);
    } catch {
      // Fall back to existing/default config if the client isn't ready yet.
    }
  }, []);

  useEffect(() => {
    setOverrides(new Map());
    void refresh();
    const unlistenPromise = listen<MediaPreviewConfigSnapshot>(
      "media-preview-config-changed",
      (event) => {
        if (event.payload) {
          setConfig(event.payload);
        } else {
          void refresh();
        }
      },
    );
    return () => {
      void unlistenPromise.then((unlisten) => unlisten());
    };
  }, [userId, refresh]);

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
      refresh,
    }),
    [
      config,
      getOverride,
      setOverride,
      isMediaVisible,
      isExternalPreviewAllowed,
      canShowInviteAvatar,
      refresh,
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
