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
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { RoomsForLayout } from "../hooks/useRooms";
import {
  loadPreviewChoices,
  previewChoiceKey,
  readPreviewChoice,
  savePreviewChoice,
  type PreviewChoices,
} from "../utils/mediaPreviewChoices";
import {
  PENDING_MEDIA_PREVIEW_CONFIG,
  applyMediaPreviewUpdate,
  isMediaItemVisible,
  shouldAutoFetchExternalPreview,
  shouldShowInviteAvatars,
  type MediaPreviewChange,
  type MediaPreviewConfigSnapshot,
} from "../utils/mediaPreviewConfig";

interface MediaPreviewContextValue {
  choicesLoaded: boolean;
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
  choicesLoaded: false,
  config: PENDING_MEDIA_PREVIEW_CONFIG,
  setOverride: () => {},
  isMediaVisible: () => false,
  isExternalPreviewAllowed: () => false,
  canShowInviteAvatar: () => false,
};

export const MediaPreviewContext = createContext<MediaPreviewContextValue>(DEFAULT_VALUE);

interface PreviewSync {
  userId: string;
  snapshot: MediaPreviewConfigSnapshot | null;
  changedScopes: (string | null)[] | null;
}

interface PreviewSettings {
  saving: boolean;
  save: (roomId: string | null, change: MediaPreviewChange) => Promise<void>;
}

const MediaPreviewSettingsContext = createContext<PreviewSettings | null>(null);

export function useMediaPreviewSettings() {
  const { config } = useMediaPreviewConfig();
  const settings = useContext(MediaPreviewSettingsContext);
  if (!settings) throw new Error("Media settings require a MediaPreviewProvider");
  return { config, ...settings };
}

export function MediaPreviewProvider({
  userId,
  children,
}: {
  userId: string;
  children: ReactNode;
}) {
  const [config, setConfig] = useState<MediaPreviewConfigSnapshot>(PENDING_MEDIA_PREVIEW_CONFIG);
  const [choices, setChoices] = useState<PreviewChoices | null>(null);
  const [saving, setSaving] = useState(false);
  const writing = useRef(false);

  const save = useCallback(async (roomId: string | null, change: MediaPreviewChange) => {
    if (writing.current || config === PENDING_MEDIA_PREVIEW_CONFIG) {
      throw new Error("Media settings are busy.");
    }
    writing.current = true;
    setSaving(true);
    try {
      const content = await invoke<Record<string, unknown>>("set_media_preview_config", {
        expectedUserId: userId, roomId, change,
      });
      setConfig((current) => {
        if (current === PENDING_MEDIA_PREVIEW_CONFIG) return current;
        return roomId === null
          ? { ...current, global: content }
          : { ...current, rooms: { ...current.rooms, [roomId]: content } };
      });
    } finally {
      writing.current = false;
      setSaving(false);
    }
  }, [config, userId]);

  const settings = useMemo(() => ({ saving, save }), [saving, save]);

  useEffect(() => {
    let active = true;
    let retry: number | undefined;
    setChoices(null);
    async function restore() {
      try {
        const saved = await loadPreviewChoices(userId);
        if (active) setChoices(saved);
      } catch {
        // An unreadable file may contain a hide. Keep automatic previews
        // blocked until the account's choices are known.
        if (active) retry = window.setTimeout(restore, 10_000);
      }
    }
    void restore();
    return () => {
      active = false;
      window.clearTimeout(retry);
    };
  }, [userId]);

  useEffect(() => {
    let active = true;
    let revision = 0;
    let retry: number | undefined;
    let unlisten: (() => void) | undefined;
    setConfig(PENDING_MEDIA_PREVIEW_CONFIG);

    async function refresh() {
      const request = ++revision;
      const next = await invoke<MediaPreviewConfigSnapshot>("get_media_preview_config", {
        expectedUserId: userId,
      }).catch(() => null);
      if (!active || request !== revision) return;
      setConfig(next ?? PENDING_MEDIA_PREVIEW_CONFIG);
      if (!next) retry = window.setTimeout(refresh, 10_000);
    }

    // Subscribe before reading so a slow startup snapshot can't undo a sync update.
    async function subscribe() {
      try {
        const stop = await listen<PreviewSync>(
          "media-preview-config-changed",
          ({ payload }) => {
            if (!active || payload.userId !== userId) return;
            ++revision;
            window.clearTimeout(retry);
            const { snapshot, changedScopes } = payload;
            if (snapshot) {
              setConfig((current) => applyMediaPreviewUpdate(current, snapshot, changedScopes));
            } else {
              setConfig(PENDING_MEDIA_PREVIEW_CONFIG);
              void refresh();
            }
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
    <MediaPreviewSettingsContext.Provider value={settings}>
      <MediaPreviewPreferences key={userId} userId={userId} config={config} choices={choices}>
        {children}
      </MediaPreviewPreferences>
    </MediaPreviewSettingsContext.Provider>
  );
}

/** Combine the current Matrix account data with this installation's item choices. */
export function MediaPreviewPreferences({ userId, config, choices, children }: {
  userId: string;
  config: MediaPreviewConfigSnapshot;
  choices: PreviewChoices | null;
  children: ReactNode;
}) {
  const [overrides, setOverrides] = useState<Map<string, boolean>>(() => new Map());

  const getOverride = useCallback((roomId: string | undefined, itemKey: string, allowSavedReveal: boolean) => {
    const key = previewChoiceKey(userId, roomId, itemKey);
    const current = overrides.get(key);
    if (current !== undefined || !roomId) return current;
    if (choices === null) return false;
    const saved = readPreviewChoice(key, choices);
    // A previous click must not initiate an external request in an encrypted
    // room or while its state is unknown. A saved hide always applies.
    if (saved && (!allowSavedReveal || config === PENDING_MEDIA_PREVIEW_CONFIG)) return undefined;
    return saved;
  }, [choices, config, overrides, userId]);

  const setOverride = useCallback((roomId: string | undefined, itemKey: string, visible: boolean) => {
    const key = previewChoiceKey(userId, roomId, itemKey);
    if (roomId) savePreviewChoice(userId, key, visible);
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
      choicesLoaded: choices !== null,
      config,
      setOverride,
      isMediaVisible,
      isExternalPreviewAllowed,
      canShowInviteAvatar,
    }),
    [
      choices,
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
