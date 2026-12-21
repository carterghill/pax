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
import type { RoomsForLayout } from "../hooks/useRooms";
import { previewChoiceKey, readPreviewChoice, savePreviewChoice } from "../utils/mediaPreviewChoices";
import {
  PENDING_MEDIA_PREVIEW_CONFIG,
  isMediaItemVisible,
  shouldAutoFetchExternalPreview,
  shouldShowInviteAvatars,
  type MediaPreviewConfigSnapshot,
} from "../utils/mediaPreviewConfig";

interface MediaPreviewContextValue {
  config: MediaPreviewConfigSnapshot;
  setOverride: (roomId: string | undefined, itemKey: string, visible: boolean) => void;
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

  useEffect(() => {
    let active = true;
    let revision = 0;
    let retry: number | undefined;
    let unlisten: (() => void) | undefined;
    setConfig(PENDING_MEDIA_PREVIEW_CONFIG);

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

  return (
    <MediaPreviewPreferences key={userId} userId={userId} config={config}>
      {children}
    </MediaPreviewPreferences>
  );
}

/** Combine the current Matrix account data with this installation's item choices. */
export function MediaPreviewPreferences({ userId, config, children }: {
  userId: string;
  config: MediaPreviewConfigSnapshot;
  children: ReactNode;
}) {
  const [overrides, setOverrides] = useState<Map<string, boolean>>(() => new Map());

  const getOverride = useCallback((roomId: string | undefined, itemKey: string, allowSavedReveal: boolean) => {
    const key = previewChoiceKey(userId, roomId, itemKey);
    const current = overrides.get(key);
    if (current !== undefined || !roomId) return current;
    const saved = readPreviewChoice(key);
    // A previous click must not initiate an external request in an encrypted
    // room or while its state is unknown. A saved hide always applies.
    if (saved && (!allowSavedReveal || config === PENDING_MEDIA_PREVIEW_CONFIG)) return undefined;
    return saved;
  }, [config, overrides, userId]);

  const setOverride = useCallback((roomId: string | undefined, itemKey: string, visible: boolean) => {
    const key = previewChoiceKey(userId, roomId, itemKey);
    if (roomId) savePreviewChoice(key, visible);
    setOverrides((prev) => {
      if (prev.get(key) === visible) return prev;
      const next = new Map(prev);
      next.set(key, visible);
      return next;
    });
  }, [userId]);

  const isMediaVisible = useCallback(
    (roomId: string | undefined, joinRule: string | null | undefined, itemKey: string) =>
      isMediaItemVisible({
        snapshot: config,
        roomId,
        joinRule,
        override: getOverride(roomId, itemKey, true),
      }),
    [config, getOverride],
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
        override: getOverride(roomId, itemKey, isEncryptedRoom === false),
      }),
    [config, getOverride],
  );

  const canShowInviteAvatar = useCallback(
    (roomId?: string | null) => shouldShowInviteAvatars(config, roomId),
    [config],
  );

  const value = useMemo<MediaPreviewContextValue>(
    () => ({
      config,
      setOverride,
      isMediaVisible,
      isExternalPreviewAllowed,
      canShowInviteAvatar,
    }),
    [
      config,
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
  getRoom?: RoomsForLayout["getRoom"];
}

const RoomMediaScopeContext = createContext<RoomMediaScopeValue>({});

export function RoomMediaScope({
  roomId,
  joinRule,
  isEncrypted,
  getRoom,
  children,
}: RoomMediaScopeValue & { children: ReactNode }) {
  const value = useMemo(
    () => ({ roomId, joinRule, isEncrypted, getRoom }),
    [roomId, joinRule, isEncrypted, getRoom],
  );
  return (
    <RoomMediaScopeContext.Provider value={value}>
      {children}
    </RoomMediaScopeContext.Provider>
  );
}

/** Resolve the original room without following its upgrade link back to the active room. */
export function HistoryMediaScope({ roomId, children }: { roomId: string; children: ReactNode }) {
  const current = useRoomMediaScope();
  if (current.roomId === roomId) return children;
  const room = current.getRoom?.(roomId, true);
  // Missing metadata must never inherit the replacement's privacy settings.
  const source = room?.id === roomId ? room : null;
  return (
    <RoomMediaScope roomId={roomId} joinRule={source?.joinRule} isEncrypted={source?.isEncrypted}>
      {children}
    </RoomMediaScope>
  );
}

export function useRoomMediaScope(): RoomMediaScopeValue {
  return useContext(RoomMediaScopeContext);
}

export function useMediaPreviewConfig(): MediaPreviewContextValue {
  return useContext(MediaPreviewContext);
}
