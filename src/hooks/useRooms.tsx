import { useEffect, useLayoutEffect, useState, useCallback, useMemo, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { withLiveActivity } from "../utils/homeRoomOrdering";
import { indexSpaceChildren } from "../utils/spaceTree";
import { Room } from "../types/matrix";
import { loadPersistedRooms, mergeRoomSnapshot, savePersistedRooms, withStableRoomName, type FetchedRoom } from "../utils/roomsCache";
import { useUserAvatarStoreOptional, type UserAvatarStore } from "../context/UserAvatarStore";
import { avatarSrc } from "../utils/avatarSrc";

// Warm a screenful of DM icons before first paint, without waiting for the
// entire account. Mounted avatars outside this group still load normally.
const AVATAR_PREPAINT_TIMEOUT_MS = 500;
async function waitForDmAvatarsDecoded(
  list: Room[],
  store: UserAvatarStore | null,
): Promise<void> {
  // Collect the first DM peer paths we're about to render. Prefer the
  // store (it's authoritative — populated from both the rooms list
  // and hydrated from localStorage on warm restart) and fall back
  // to the room's own avatarUrl on cold start when the store might
  // not have the entry yet.
  const urls: string[] = [];
  const limit = Math.ceil(window.innerHeight / 32) + 2;
  const seen = new Set<string>();
  for (const r of list) {
    if (urls.length >= limit) break;
    if (!r.isDirect || !r.dmPeerUserId || r.membership === "invited") continue;
    const fromStore = store?.lookup(r.dmPeerUserId);
    const url = typeof fromStore === "string" && fromStore
      ? fromStore
      : r.avatarUrl;
    if (!url) continue;
    if (seen.has(url)) continue;
    seen.add(url);
    urls.push(url);
  }

  if (urls.length === 0) return;

  const decodes = urls.map((u) => {
    const src = avatarSrc(u);
    if (!src) return Promise.resolve();
    return new Promise<void>((resolve) => {
      const img = new Image();
      img.decoding = "sync";
      // `onload` + `decode()` together ensure the pixels are in
      // the image cache AND pre-decoded, so a subsequent
      // `<img src={same}>` mount paints in the same frame. Any
      // error (stale path, asset-protocol 403, etc.) resolves
      // rather than rejects — we don't want one bad avatar to
      // block the whole sidebar.
      const done = () => resolve();
      img.onload = () => {
        if (typeof img.decode === "function") {
          img.decode().then(done, done);
        } else {
          done();
        }
      };
      img.onerror = done;
      img.src = src;
    });
  });

  // Race `Promise.all(decodes)` against a hard timeout so a stuck
  // fetch doesn't pin the loading screen forever.
  await Promise.race([
    Promise.all(decodes),
    new Promise<void>((resolve) => setTimeout(resolve, AVATAR_PREPAINT_TIMEOUT_MS)),
  ]);
}

export type RoomsForLayout = {
  rooms: Room[];
  spaces: Room[];
  childrenBySpace: (spaceId: string | null) => Room[];
  roomsBySpace: (spaceId: string | null) => Room[];
  getRoom: (roomId: string, includeHistory?: boolean) => Room | null;
  fetchRooms: () => Promise<Room[]>;
  markInviteSeen: (roomId: string) => void;
  upsertOptimisticRoom: (room: Room) => void;
};

export function useRooms(userId: string | null) {
  const [fetchedRooms, setFetchedRooms] = useState<Room[]>([]);
  const [optimisticRooms, setOptimisticRooms] = useState<Room[]>([]);
  const [liveActivity, setLiveActivity] = useState(() => new Map<string, number>());
  const [initialLoadComplete, setInitialLoadComplete] = useState(() => !userId);
  const refreshSession = useRef({ userId, fetching: false });
  const fetchedRoomsRef = useRef<Room[]>([]);
  const optimisticRoomsRef = useRef<Room[]>([]);

  // For 1:1 DMs, `get_rooms` returns the peer's avatar on the room row —
  // prime the global store so every <UserAvatar userId={peer}/> instance
  // renders the same resolved path without a separate fetch.
  const userAvatarStore = useUserAvatarStoreOptional();
  const primeDmPeerAvatars = useCallback(
    (list: Room[]) => {
      if (!userAvatarStore) return;
      userAvatarStore.primeMany(
        list
          .filter((r) => r.isDirect && r.dmPeerUserId)
          .map((r) => ({ userId: r.dmPeerUserId as string, avatarUrl: r.avatarUrl })),
      );
    },
    [userAvatarStore],
  );
  const refreshRooms = useCallback(async (prepaint: boolean): Promise<Room[]> => {
    const session = refreshSession.current;
    if (!userId || session.userId !== userId || session.fetching) return [];
    session.fetching = true;
    try {
      const list = await invoke<FetchedRoom[]>("get_rooms");
      if (session !== refreshSession.current) return [];
      primeDmPeerAvatars(list);
      if (prepaint) {
        await waitForDmAvatarsDecoded(list, userAvatarStore);
        if (session !== refreshSession.current) return [];
      }

      const optimistic = optimisticRoomsRef.current;
      const merged = mergeRoomSnapshot(fetchedRoomsRef.current, list, optimistic);
      const fetchedIds = new Set(merged.map((room) => room.id));
      const pending = optimistic.filter((room) => !fetchedIds.has(room.id));
      fetchedRoomsRef.current = merged;
      optimisticRoomsRef.current = pending;
      setFetchedRooms(merged);
      setOptimisticRooms(pending);
      savePersistedRooms(userId, merged);
      return [...merged, ...pending];
    } catch (error) {
      console.error("Failed to fetch rooms:", error);
      return [];
    } finally {
      session.fetching = false;
    }
  }, [userId, primeDmPeerAvatars, userAvatarStore]);
  const fetchRooms = useCallback(() => refreshRooms(false), [refreshRooms]);

  const upsertOptimisticRoom = useCallback((room: Room) => {
    const pending = [room, ...optimisticRoomsRef.current.filter((existing) => existing.id !== room.id)];
    optimisticRoomsRef.current = pending;
    setOptimisticRooms(pending);
  }, []);

  const markInviteSeen = useCallback((roomId: string) => {
    if (!userId) return;
    const rooms = fetchedRoomsRef.current;
    const invite = rooms.find((room) => room.id === roomId);
    if (invite?.membership !== "invited" || invite.inviteSeen) return;
    const next = rooms.map((room) => room === invite ? { ...room, inviteSeen: true } : room);
    fetchedRoomsRef.current = next;
    setFetchedRooms(next);
    savePersistedRooms(userId, next);
  }, [userId]);

  // Decode the first sidebar icons from persisted paths while refreshing room data.
  useLayoutEffect(() => {
    refreshSession.current = { userId, fetching: false };
    const cached = userId ? loadPersistedRooms(userId) : null;
    fetchedRoomsRef.current = cached ?? [];
    optimisticRoomsRef.current = [];
    setLiveActivity(new Map());
    setFetchedRooms(fetchedRoomsRef.current);
    setOptimisticRooms([]);
    setInitialLoadComplete(!userId);
    let cancelled = false;
    if (cached) {
      void waitForDmAvatarsDecoded(cached, userAvatarStore).then(() => {
        if (!cancelled) setInitialLoadComplete(true);
      });
    }
    return () => {
      cancelled = true;
      refreshSession.current = { userId: null, fetching: false };
    };
  }, [userId, userAvatarStore]);

  // The first sync can contain a leave or unlink that happened while Pax was
  // closed. Register before reading so that update cannot race the warm cache.
  useEffect(() => {
    if (!userId) return;
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout>;
    const refreshWhenIdle = () => {
      if (cancelled) return;
      if (refreshSession.current.fetching) timer = setTimeout(refreshWhenIdle, 500);
      else void fetchRooms();
    };
    const schedule = () => {
      if (cancelled) return;
      clearTimeout(timer);
      timer = setTimeout(refreshWhenIdle, 500);
    };
    const listeners = ["rooms-changed", "sync-ready"].map((event) => listen(event, schedule));
    const session = refreshSession.current;
    listeners.push(listen<{ userId: string; timestamps: Record<string, number> }>(
      "rooms-recency-changed", ({ payload }) => {
        if (cancelled || session !== refreshSession.current || payload.userId !== userId) return;
        setLiveActivity((previous) => {
          const next = new Map(previous);
          for (const [id, ts] of Object.entries(payload.timestamps)) {
            next.set(id, Math.max(next.get(id) ?? 0, ts));
          }
          return next;
        });
      },
    ));
    void Promise.allSettled(listeners).then(async () => {
      if (cancelled) return;
      await refreshRooms(true);
      if (!cancelled) setInitialLoadComplete(true);
    });
    return () => {
      cancelled = true;
      clearTimeout(timer);
      for (const listener of listeners) void listener.then((unlisten) => unlisten(), () => {});
    };
  }, [userId, fetchRooms, refreshRooms]);

  const allRooms = useMemo(() => {
    if (!optimisticRooms.length) return fetchedRooms;
    const pending = new Map(optimisticRooms.map((room) => [room.id, room]));
    const rooms = fetchedRooms.map((room) => {
      const optimistic = pending.get(room.id);
      pending.delete(room.id);
      const named = withStableRoomName(optimistic, room);
      // A locally acknowledged link can arrive before the next sync refresh.
      if (!named.parentSpaceIds.length && optimistic?.parentSpaceIds.length) {
        return { ...named, parentSpaceIds: optimistic.parentSpaceIds, spaceChildOrders: optimistic.spaceChildOrders };
      }
      return named;
    });
    return [...rooms, ...pending.values()];
  }, [fetchedRooms, optimisticRooms]);

  const roomsById = useMemo(() => {
    const byId = new Map(allRooms.map((room) => [room.id, withLiveActivity(room, liveActivity)]));
    for (const room of byId.values()) {
      if (!room.historyRoomIds?.length) continue;
      const parents = new Set(room.parentSpaceIds);
      const orders = { ...room.spaceChildOrders };
      for (const id of room.historyRoomIds) {
        const historical = byId.get(id);
        if (!historical) continue;
        for (const parent of historical.parentSpaceIds) {
          parents.add(parent);
          const historicalOrder = historical.spaceChildOrders?.[parent];
          if (historicalOrder) orders[parent] = historicalOrder;
        }
      }
      byId.set(room.id, { ...room, parentSpaceIds: [...parents], spaceChildOrders: orders });
    }
    return byId;
  }, [allRooms, liveActivity]);
  const rooms = useMemo(() => Array.from(roomsById.values()).filter((room) =>
    !room.replacementRoomId || !roomsById.has(room.replacementRoomId)
  ), [roomsById]);
  const spaces = useMemo(() => rooms.filter((r) => r.isSpace), [rooms]);

  const { roomsBySpace, childrenBySpace } = useMemo(() => indexSpaceChildren(rooms), [rooms]);

  const getRoom = useCallback((roomId: string, includeHistory = false) => {
    const room = roomsById.get(roomId);
    if (!includeHistory && room?.replacementRoomId) return roomsById.get(room.replacementRoomId) ?? room;
    return room ?? null;
  }, [roomsById]);

  return {
    rooms,
    spaces,
    roomsBySpace,
    childrenBySpace,
    getRoom,
    fetchRooms,
    markInviteSeen,
    upsertOptimisticRoom,
    initialLoadComplete,
  };
}
