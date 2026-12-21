import { createContext, useContext, useEffect, useMemo, useSyncExternalStore, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { threadActivity, ThreadReads, type ThreadActivity, type ReceiptPosition } from "../features/chat/messages/threadReads";
import type { RoomThread } from "../features/chat/messages/roomThreads";
import type { Message } from "../types/matrix";

function createInbox(userId: string) {
  const store = new ThreadReads(userId, localStorage);
  const seeded = new Set<string>();
  const pending = new Map<string, Set<string>>();
  let active = true;
  function refresh(roomId: string, roots: Iterable<string>, force = false) {
    const queued = pending.get(roomId) ?? new Set<string>();
    for (const id of roots) {
      const key = JSON.stringify([roomId, id]);
      if (!force && seeded.has(key)) continue;
      seeded.add(key);
      queued.add(id);
    }
    if (!queued.size || pending.has(roomId)) return;
    pending.set(roomId, queued);
    // Combine a batch of live replies or a newly loaded page into one SDK lookup.
    queueMicrotask(async () => {
      pending.delete(roomId);
      const ids = [...queued];
      while (active && ids.length) {
        const rootIds = ids.splice(0, 128);
        try {
          const positions = await invoke<ReceiptPosition[]>("get_thread_read_positions", {
            roomId, expectedUserId: userId, rootIds,
          });
          if (active) store.acknowledge(roomId, positions);
        } catch {
          for (const id of rootIds) seeded.delete(JSON.stringify([roomId, id]));
        }
      }
    });
  }
  function observe(roomId: string, activity: ThreadActivity[]) {
    store.observe(roomId, activity);
    refresh(roomId, activity.map(a => a.rootId));
  }
  function start() {
    active = true;
    const seed = () => {
      for (const id of store.roomIds()) refresh(id, store.snapshot(id), true);
    };
    const listeners = [
      listen<ThreadActivity & { userId: string; roomId: string }>("room-thread-reply", ({ payload }) => {
        if (active && payload.userId === userId) observe(payload.roomId, [payload]);
      }),
      listen<{ userId: string; roomId: string; eventId: string; rootId: string | null }>("room-thread-receipt", ({ payload }) => {
        if (!active || payload.userId !== userId) return;
        const roots = store.snapshot(payload.roomId);
        if (!roots.size) return;
        if (payload.rootId) {
          store.acknowledge(payload.roomId, [{ ...payload, timestamp: null }]);
          if (store.snapshot(payload.roomId).has(payload.rootId)) refresh(payload.roomId, [payload.rootId], true);
        } else {
          refresh(payload.roomId, roots, true);
        }
      }),
      listen<{ roomId: string; redactedEventId: string }>("room-message-redacted", ({ payload }) => {
        if (active) store.remove(payload.roomId, payload.redactedEventId);
      }),
      listen("sync-ready", seed),
    ];
    seed();
    return () => {
      active = false;
      for (const sub of listeners) void sub.then(stop => stop(), () => {});
    };
  }
  return { store, observe, start };
}

const InboxContext = createContext<ReturnType<typeof createInbox> | null>(null);

export function ThreadReadsProvider({ userId, children }: { userId: string; children: ReactNode }) {
  const inbox = useMemo(() => createInbox(userId), [userId]);
  useEffect(() => inbox.start(), [inbox]);
  return <InboxContext.Provider value={inbox}>{children}</InboxContext.Provider>;
}

export function useThreadInbox() {
  const inbox = useContext(InboxContext);
  if (!inbox) throw new Error("Missing ThreadReadsProvider");
  return inbox;
}

export function useUnreadThreads(roomId?: string | null) {
  const { store } = useThreadInbox();
  return useSyncExternalStore(store.subscribe, () => store.snapshot(roomId ?? ""));
}

export function useObserveThreads(
  roomId: string | null, threads: ReadonlyMap<string, RoomThread>,
  replies: ReadonlyMap<string, Message[]>, userId: string, ignored: ReadonlySet<string>,
) {
  const inbox = useThreadInbox();
  useEffect(() => {
    if (roomId) inbox.observe(roomId, threadActivity(threads, replies, userId, ignored));
  }, [inbox, roomId, threads, replies, userId, ignored]);
}
