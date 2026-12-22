import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { Message } from "../types/matrix";
import { getShowPublicReceipts, subscribeReceiptPrefs } from "../utils/readReceiptPrefs";
import { dmStatuses, PublicReadPositions, receiptEventIds, type PublicReceipt } from "../features/chat/messages/publicReceipts";

interface Changes {
  roomId: string;
  accountId: string;
  receipts: PublicReceipt[];
}

const noReaders = new Map<string, string[]>();

export function usePublicReadReceipts(
  roomId: string, accountId: string, rootId: string | null, messages: Message[],
  ignored: ReadonlySet<string>, ready: boolean, dmPeerUserId?: string | null,
) {
  const show = useSyncExternalStore(subscribeReceiptPrefs, getShowPublicReceipts, () => false);
  const enabled = show && ready;
  const ids = useMemo(() => enabled ? receiptEventIds(messages, rootId) : [], [messages, rootId, enabled]);
  const view = useMemo(() => ({ roomId, accountId, rootId, enabled }), [roomId, accountId, rootId, enabled]);
  const [result, setResult] = useState<{ view: typeof view; readers: Map<string, string[]> }>();
  const display = useRef<(ids: string[], ignored: ReadonlySet<string>) => void>(undefined);

  useEffect(() => {
    if (!enabled) return;
    let active = true;
    let listening = false;
    let positions = new PublicReadPositions();
    const loaded = new Set<string>();
    let targets: string[] = [];
    let hidden: ReadonlySet<string> = new Set();
    let previous = noReaders;
    function publish() {
      const readers = positions.byMessage(targets, accountId, hidden);
      // Avoid rerendering every row with avatars when just one reader moves.
      let changed = readers.size !== previous.size;
      for (const [eventId, users] of readers) {
        const old = previous.get(eventId);
        if (old && old.length === users.length && old.every((id, i) => id === users[i])) {
          readers.set(eventId, old);
        } else {
          changed = true;
        }
      }
      if (!changed) return;
      previous = readers;
      setResult({ view, readers });
    }

    async function seed() {
      if (!listening || !active) return;
      const current = positions;
      const missing = targets.filter(id => !loaded.has(id));
      for (const id of missing) loaded.add(id);
      while (active && current === positions && missing.length) {
        const eventIds = missing.splice(-96);
        try {
          const receipts = await invoke<PublicReceipt[]>("get_public_read_receipts", {
            roomId, expectedUserId: accountId, rootId, eventIds,
          });
          if (active && current === positions && current.apply(receipts, rootId, true)) publish();
        } catch {
          if (current === positions) for (const id of eventIds) loaded.delete(id);
        }
      }
    }

    display.current = (next, ignored) => {
      targets = next;
      hidden = ignored;
      const current = new Set(targets);
      for (const id of loaded) if (!current.has(id)) loaded.delete(id);
      publish();
      void seed();
    };
    const subscriptions = [
      listen<Changes>("room-public-receipts", ({ payload }) => {
        if (!active || payload.roomId !== roomId || payload.accountId !== accountId) return;
        if (positions.apply(payload.receipts, rootId)) publish();
      }),
      listen("sync-ready", () => {
        if (!active) return;
        positions = new PublicReadPositions();
        loaded.clear();
        publish();
        void seed();
      }),
    ];
    // Register before looking up saved positions to avoid a gap during loads.
    void Promise.allSettled(subscriptions).then(() => { listening = true; void seed(); });
    return () => {
      active = false;
      display.current = undefined;
      for (const sub of subscriptions) void sub.then(stop => stop(), () => {});
    };
  }, [view, enabled, accountId, roomId, rootId]);

  useEffect(() => { display.current?.(ids, ignored); }, [view, ids, ignored]);
  const readers = enabled && result?.view === view ? result.readers : noReaders;
  return useMemo(() => {
    if (!dmPeerUserId) return { readers };
    const statuses = enabled && !ignored.has(dmPeerUserId) && dmPeerUserId !== accountId
      ? dmStatuses(messages, rootId, accountId, dmPeerUserId, readers)
      : undefined;
    return { readers: noReaders, statuses };
  }, [dmPeerUserId, enabled, ignored, messages, rootId, accountId, readers]);
}
