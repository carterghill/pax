import { useEffect, useLayoutEffect, useState, useCallback, useMemo, useRef, useSyncExternalStore } from "react";
import { getLocalMessages, getMessages, getMessagesAroundEvent } from "../features/chat/api";
import { listen } from "@tauri-apps/api/event";
import { useUserAvatarStoreOptional } from "../context/UserAvatarStore";
import { useIgnoredUsers } from "../context/IgnoredUsersContext";
import { MessageCache, sessionCache } from "../features/chat/messages/messageCache";
import { projectMessages } from "../features/chat/messages/ignoredUsers";
import { isTimelineNotice } from "../features/chat/messages/messageListUtils";
import { projectCallHistory, trimTimelineWindow } from "../features/chat/messages/callHistory";
import type { Message, MessageEditPayload, MessageReactionPayload } from "../types/matrix";

/* ------------------------------------------------------------------ */
/*  Payload types for sync events                                      */
/* ------------------------------------------------------------------ */

export interface RoomMessagePayload {
  roomId: string;
  message: Message;
}

interface LatestTimelineFetch {
  roomId: string;
  updates: Map<string, Message>;
  latestEventId: string | null;
}

export interface MessageRedactedPayload {
  roomId: string;
  redactedEventId: string;
}

/* ------------------------------------------------------------------ */
/*  Constants                                                          */
/* ------------------------------------------------------------------ */

/** Maximum visible rows in the active room; call signals share one row. */
const WINDOW_SIZE = 100;

/** Messages fetched per backward-pagination request. */
const PAGE_SIZE = 50;

/** Messages fetched for the initial load and jumpToRecent. */
const INITIAL_LOAD_SIZE = 50;

/**
 * Persist only when the in-memory list matches a single tail fetch:
 * at-latest, no backward pagination in this visit, and count ≤ initial load
 * (so `olderToken` still matches this window).
 */
function trySaveRoomMessagesCache(
  cache: MessageCache,
  roomId: string,
  snapshot: {
    messages: Message[];
    olderToken: string | null;
    isAtLatest: boolean;
    hasLoadedOlder: boolean;
  },
) {
  if (!snapshot.isAtLatest || snapshot.hasLoadedOlder || cache.recentTail(roomId)) return;
  const trimmed = snapshot.messages.filter((m) => !m.eventId.startsWith("local:"));
  if (trimmed.length === 0) return;
  if (projectCallHistory(trimmed).messages.length > INITIAL_LOAD_SIZE) return;
  cache.put(roomId, {
    messages: trimmed,
    olderToken: snapshot.olderToken,
    isAtLatest: true,
  });
}

/* ------------------------------------------------------------------ */
/*  Pure helpers                                                       */
/* ------------------------------------------------------------------ */

// History and sync deliver fresh JSON objects even for an unchanged Matrix event.
function reuseMessage(previous: Message | undefined, incoming: Message): Message {
  return previous && JSON.stringify(previous) === JSON.stringify(incoming) ? previous : incoming;
}

function mergeTimelineUpdates(current: Message[], updates: Message[]): Message[] {
  const byId = new Map(current.map((message) => [message.eventId, message]));
  let changed = false;
  for (const message of updates) {
    const previous = byId.get(message.eventId);
    if (!message.decryptionFailed || !previous || previous.decryptionFailed) {
      const next = reuseMessage(previous, message);
      if (next !== previous) {
        byId.set(message.eventId, next);
        changed = true;
      }
    }
  }
  return changed
    ? trimTimelineWindow([...byId.values()].sort((a, b) => a.timestamp - b.timestamp), WINDOW_SIZE, "latest")
    : current;
}

function revokeLocalPreviewIfNeeded(m: Message) {
  const u = m.localImagePreviewObjectUrl;
  if (u && u.startsWith("blob:")) {
    try {
      URL.revokeObjectURL(u);
    } catch {
      /* ok */
    }
  }
}

function removeMatchingLocalEchoes(
  prev: Message[],
  incoming: Message,
  currentUserId: string | null | undefined,
): Message[] {
  if (incoming.sticker || !currentUserId || incoming.sender !== currentUserId) return prev;

  const toRemove = prev.filter((m) => {
    if (!m.eventId.startsWith("local:")) return false;
    if (m.sender !== incoming.sender) return false;
    if (m.threadRootId !== incoming.threadRootId) return false;
    if (m.body !== incoming.body) return false;
    if (incoming.fileMediaRequest) {
      return m.fileDisplayName === incoming.fileDisplayName;
    }
    if (incoming.imageMediaRequest) {
      return Boolean(m.localImagePreviewObjectUrl);
    }
    if (incoming.videoMediaRequest) {
      return (
        m.fileDisplayName === incoming.fileDisplayName &&
        m.fileMime === incoming.fileMime
      );
    }
    return false;
  });

  if (toRemove.length === 0) return prev;
  toRemove.forEach(revokeLocalPreviewIfNeeded);
  const drop = new Set(toRemove.map((m) => m.eventId));
  return prev.filter((m) => !drop.has(m.eventId));
}

export { clearMessageCache } from "../features/chat/messages/messageCache";

// Keep listening even when no chat is mounted.
export function useMessageUpdates() {
  useEffect(() => {
    const invalidations = [
      listen<string[]>("timelines-changed", ({ payload }) => sessionCache.synced(payload)),
      listen("sync-ready", () => sessionCache.invalidateTails()),
      listen("ignored-users-changed", () => sessionCache.invalidateTails()),
      listen("encryption-keys-received", () => sessionCache.invalidateTails()),
    ];
    const unlisten = listen<MessageRedactedPayload>("room-message-redacted", ({ payload }) => {
      sessionCache.redact(payload.roomId, payload.redactedEventId);
    });
    const unReact = listen<MessageReactionPayload>("room-message-reaction", ({ payload }) => {
      sessionCache.react(payload);
    });
    const unEdit = listen<MessageEditPayload>("room-message-edit", ({ payload }) => {
      sessionCache.edit(payload);
    });
    const unTag = listen<{ roomId: string; tagged: boolean }>("room-notice-tag", ({ payload }) => {
      sessionCache.serverNoticeTag(payload.roomId, payload.tagged);
    });
    return () => {
      for (const listener of invalidations) void listener.then(stop => stop());
      void unlisten.then((stop) => stop());
      void unEdit.then((stop) => stop());
      void unReact.then((stop) => stop());
      void unTag.then((stop) => stop());
    };
  }, []);
}

/** Re-evaluate all copies of a row, including search hits and off-window thread replies. */
export function useMessageProjection(roomId: string | null | readonly string[]) {
  const cache = sessionCache;
  const revision = useSyncExternalStore(cache.subscribeChanges, () =>
    typeof roomId === "string" ? cache.revision(roomId)
      : roomId?.reduce((sum, id) => sum + cache.revision(id), 0) ?? 0);
  return useCallback((messages: Message[], source = typeof roomId === "string" ? roomId : null) =>
    source ? cache.project(source, messages) : messages, [cache, roomId, revision]);
}

/* ------------------------------------------------------------------ */
/*  Hook                                                               */
/* ------------------------------------------------------------------ */

export function useMessages(roomId: string | null, currentUserId: string | null = null) {
  const cache = sessionCache;
  const { userIds: ignoredUsers, revision: ignoreListRevision } = useIgnoredUsers();
  const previousIgnoredUsers = useRef(ignoredUsers);
  // Feed the global user-avatar store from every message batch we fetch so
  // sidebars/members/headers can resolve sender avatars without a separate
  // round-trip. Clearing is delegated to the store's own event listeners
  // (account changes and avatar-specific invalidation).
  const userAvatarStore = useUserAvatarStoreOptional();
  const primeAvatarsFromMessages = useCallback(
    (msgs: Message[]) => {
      if (!userAvatarStore || msgs.length === 0) return;
      userAvatarStore.primeMany(
        msgs.filter((m) => !isTimelineNotice(m))
          .map((m) => ({ userId: m.sender, avatarUrl: m.avatarUrl })),
      );
    },
    [userAvatarStore],
  );
  const primeAvatarsFromMessagesRef = useRef(primeAvatarsFromMessages);
  primeAvatarsFromMessagesRef.current = primeAvatarsFromMessages;

  /* ---- State ---- */
  const [messages, setMessages] = useState<Message[]>([]);
  const [olderToken, setOlderToken] = useState<string | null>(null);
  const [isAtLatest, setIsAtLatest] = useState(true);
  const [latestCursor, setLatestCursor] = useState<{ roomId: string | null; eventId: string | null }>({ roomId: null, eventId: null });
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [initialLoading, setInitialLoading] = useState(false);
  const [initialFetchFinishedFor, setInitialFetchFinishedFor] = useState<string | null>(null);
  const [pendingRecentCount, setPendingRecentCount] = useState(0);

  /* ---- Refs (sync reads across callbacks) ---- */
  const messagesRef = useRef<Message[]>(messages);
  messagesRef.current = messages;
  const olderTokenRef = useRef<string | null>(olderToken);
  olderTokenRef.current = olderToken;
  const isAtLatestRef = useRef(isAtLatest);
  isAtLatestRef.current = isAtLatest;
  const activeRoomIdRef = useRef(roomId);
  activeRoomIdRef.current = roomId;
  const loadingLockRef = useRef(false);
  const initialFetchingRef = useRef(false);
  const latestFetchRef = useRef<LatestTimelineFetch | null>(null);
  const contextRequestRef = useRef<symbol | null>(null);
  const latestPageRequestedAt = useRef(0);
  /** True after `loadOlder` / `loadMessagesAroundEvent` — tail-only cache would have wrong pagination. */
  const hasLoadedOlderRef = useRef(false);
  const prevRoomIdRef = useRef<string | null>(null);
  /* ---- Commit helper ---- */

  const commit = useCallback(
    (next: Message[], token: string | null, atLatest: boolean) => {
      // Recheck at commit in case a redaction arrived after the batch was prepared.
      const target = activeRoomIdRef.current;
      if (target) next = cache.withoutRedacted(target, next);
      messagesRef.current = next;
      olderTokenRef.current = token;
      isAtLatestRef.current = atLatest;
      setMessages(next);
      setOlderToken(token);
      setIsAtLatest(atLatest);
    },
    [cache],
  );

  const fetchLatest = useCallback(async (target: string) => {
    const requestedAt = Date.now();
    const request = cache.beginTail(target, requestedAt);
    const fetch: LatestTimelineFetch = { roomId: target, updates: new Map(), latestEventId: null };
    latestFetchRef.current = fetch;
    try {
      const batch = await getMessages({
        roomId: target,
        from: null,
        limit: INITIAL_LOAD_SIZE,
      });
      if (latestFetchRef.current !== fetch || activeRoomIdRef.current !== target) return null;
      latestPageRequestedAt.current = requestedAt;

      const recent = cache.withoutRedacted(target, batch.messages).slice().reverse();
      const byId = new Map(recent.map((message) => [message.eventId, message]));
      for (const message of messagesRef.current) {
        if (!message.decryptionFailed && byId.get(message.eventId)?.decryptionFailed) {
          byId.set(message.eventId, message);
        }
      }
      // Keep sync updates that arrived while the history request was in flight.
      const latestEventId = fetch.latestEventId && !byId.has(fetch.latestEventId)
        ? fetch.latestEventId
        : batch.latestEventId ?? null;
      for (const [id, message] of fetch.updates) {
        if (!byId.has(id) || (byId.get(id)?.decryptionFailed && !message.decryptionFailed)) {
          byId.set(id, message);
        }
      }
      return {
        messages: trimTimelineWindow([...byId.values()].sort((a, b) => a.timestamp - b.timestamp), WINDOW_SIZE, "latest"),
        prevBatch: batch.prevBatch,
        latestEventId,
        request,
      };
    } finally {
      if (latestFetchRef.current === fetch) latestFetchRef.current = null;
    }
  }, [cache]);

  /* ================================================================ */
  /*  Room switch: synchronous blank before paint                      */
  /* ================================================================ */

  useLayoutEffect(() => {
    const switchingFrom = prevRoomIdRef.current;
    if (switchingFrom != null && switchingFrom !== roomId) {
      trySaveRoomMessagesCache(cache, switchingFrom, {
        messages: messagesRef.current,
        olderToken: olderTokenRef.current,
        isAtLatest: isAtLatestRef.current,
        hasLoadedOlder: hasLoadedOlderRef.current,
      });
    }
    prevRoomIdRef.current = roomId;
    setInitialFetchFinishedFor(null);
    setLatestCursor({ roomId, eventId: null });

    loadingLockRef.current = false;
    initialFetchingRef.current = false;
    latestFetchRef.current = null;
    contextRequestRef.current = null;
    latestPageRequestedAt.current = 0;
    setLoadingOlder(false);
    setPendingRecentCount(0);

    if (!roomId) {
      for (const m of messagesRef.current) revokeLocalPreviewIfNeeded(m);
      commit([], null, true);
      setInitialLoading(false);
      hasLoadedOlderRef.current = false;
      return;
    }

    for (const m of messagesRef.current) revokeLocalPreviewIfNeeded(m);

    hasLoadedOlderRef.current = false;

    const cached = cache.get(roomId);
    if (cached) {
      commit(cached.messages, cached.olderToken, cached.isAtLatest);
      primeAvatarsFromMessagesRef.current(cached.messages);
      // Keep the snapshot as a fallback if the fetch fails, and wait before showing its placeholders.
      setInitialLoading(cached.messages.some((message) => message.decryptionFailed));
    } else {
      commit([], null, true);
      setInitialLoading(true);
    }
  }, [roomId, cache, commit]);

  /* ================================================================ */
  /*  Room switch: async initial fetch                                 */
  /* ================================================================ */

  useEffect(() => {
    if (!roomId) return;

    let cancelled = false;
    const target = roomId;
    const recent = cache.recentTail(target);
    if (recent) {
      // Preserve the actual fetch time for read receipts and notification clearing.
      latestPageRequestedAt.current = recent.requestedAt;
      setLatestCursor({ roomId: target, eventId: recent.latestEventId });
      setInitialFetchFinishedFor(target);
      setInitialLoading(false);
      return;
    }
    // Race the SDK's local tail against the network only on a memory miss.
    // Never overwrite a sync update, another room, or an authoritative page.
    let reconciled = false;
    if (!messagesRef.current.length) {
      const revision = cache.revision(target);
      void getLocalMessages(target).then(batch => {
        if (!batch?.messages.length || cancelled || reconciled || sessionCache !== cache ||
            activeRoomIdRef.current !== target || messagesRef.current.length ||
            cache.revision(target) !== revision || contextRequestRef.current) return;
        const rows = cache.localPreview(target, batch);
        if (!rows.length) return;
        commit(rows, null, true);
        primeAvatarsFromMessagesRef.current(rows);
        setInitialLoading(false);
      }).catch(() => { /* The normal fetch also handles unavailable local stores. */ });
    }

    let cancelRetry: (() => void) | undefined;
    const reconcile = async () => {
      initialFetchingRef.current = true;
      try {
        const batch = await fetchLatest(target);
        if (!batch || cancelled || sessionCache !== cache || activeRoomIdRef.current !== target) return;
        reconciled = true;
        const msgs = batch.messages;
        setLatestCursor({ roomId: target, eventId: batch.latestEventId });
        commit(msgs, batch.prevBatch, true);
        primeAvatarsFromMessagesRef.current(msgs);
        cache.put(target, {
          messages: msgs,
          olderToken: batch.prevBatch,
          isAtLatest: true,
        }, batch.request, batch.latestEventId);
        setPendingRecentCount(0);
      } catch (e) {
        if (cancelled || activeRoomIdRef.current !== target) return;
        console.error("[useMessages] initial fetch error:", e);
        // A local-only preview has no server cursor. Recover on the next
        // successful sync without polling or replacing a jump into history.
        if (cancelRetry) return;
        cancelRetry = cache.onNextSync(() => {
          if (cancelled || sessionCache !== cache || activeRoomIdRef.current !== target ||
              !isAtLatestRef.current || loadingLockRef.current || latestPageRequestedAt.current ||
              messagesRef.current.some(message => message.eventId.startsWith("local:"))) return;
          void reconcile();
        });
      } finally {
        if (!cancelled && activeRoomIdRef.current === target) {
          initialFetchingRef.current = false;
          setInitialFetchFinishedFor(target);
          setInitialLoading(false);
        }
      }
    };
    void reconcile();

    return () => {
      cancelled = true;
      cancelRetry?.();
      initialFetchingRef.current = false;
    };
  }, [roomId, cache, commit, fetchLatest]);

  /* ================================================================ */
  /*  Sync event listeners                                             */
  /* ================================================================ */

  useLayoutEffect(() => cache.subscribe((target, eventId) => {
    if (target !== roomId) return;
    latestFetchRef.current?.updates.delete(eventId);
    const victim = messagesRef.current.find((m) => m.eventId === eventId);
    if (!victim) return;
    revokeLocalPreviewIfNeeded(victim);
    const next = messagesRef.current.filter((m) => m.eventId !== eventId);
    messagesRef.current = next;
    setMessages(next);
  }), [cache, roomId]);

  useEffect(() => {
    if (!roomId) return;

    const onTimelineEntry = ({ roomId: rid, message }: RoomMessagePayload) => {
      // A later reader must see events received since the request started.
      cache.forgetPendingPages(rid);
      if (rid !== roomId || activeRoomIdRef.current !== roomId) return;
      if (cache.isRedacted(rid, message.eventId)) return;
      const existing = messagesRef.current.find((m) => m.eventId === message.eventId);
      if (existing && !existing.decryptionFailed && message.decryptionFailed) return;
      const alreadyVisible = existing !== undefined;
      const isNotice = isTimelineNotice(message);
      const fetch = latestFetchRef.current;
      if (fetch?.roomId === roomId) {
        fetch.updates.set(message.eventId, message);
        if (!alreadyVisible) fetch.latestEventId = message.eventId;
      }
      if (!alreadyVisible) {
        setLatestCursor({ roomId, eventId: message.eventId });
      }

      if (!isAtLatestRef.current) {
        if (!alreadyVisible && !isNotice && !message.threadRootId) setPendingRecentCount((c) => c + 1);
        return;
      }

      let prev = messagesRef.current;
      if (!isNotice) prev = removeMatchingLocalEchoes(prev, message, currentUserId);

      const idx = prev.findIndex((m) => m.eventId === message.eventId);

      let next: Message[];
      if (idx !== -1) {
        const old = prev[idx];
        const replacement = reuseMessage(old, {
          ...message,
          senderName: isNotice ? message.senderName ?? old.senderName : message.senderName,
        });
        if (replacement === old && prev === messagesRef.current) return;
        next = prev;
        if (replacement !== old) {
          revokeLocalPreviewIfNeeded(old);
          next = prev.slice();
          next[idx] = replacement;
        }
      } else {
        next = [...prev, message];
        if (
          next.length >= 2 &&
          next[next.length - 2].timestamp > message.timestamp
        ) {
          next.sort((a, b) => a.timestamp - b.timestamp);
        }
        next = trimTimelineWindow(next, WINDOW_SIZE, "latest");
      }
      primeAvatarsFromMessagesRef.current([message]);
      messagesRef.current = next;
      setMessages(next);
    };
    const unMsg = listen<RoomMessagePayload>("room-message", ({ payload }) => onTimelineEntry(payload));
    const unNotice = listen<RoomMessagePayload>("room-timeline-notice", ({ payload }) => onTimelineEntry(payload));

    return () => {
      unMsg.then((fn) => fn());
      unNotice.then((fn) => fn());
    };
  }, [roomId, currentUserId, cache]);

  /* ================================================================ */
  /*  loadOlder                                                        */
  /* ================================================================ */

  const loadOlder = useCallback(async () => {
    if (
      !roomId ||
      loadingLockRef.current ||
      initialFetchingRef.current ||
      olderTokenRef.current === null
    ) {
      return;
    }

    const target = roomId;
    const fromToken = olderTokenRef.current;
    loadingLockRef.current = true;
    setLoadingOlder(true);

    try {
      const batch = await getMessages({
        roomId: target,
        from: fromToken,
        limit: PAGE_SIZE,
      });
      if (activeRoomIdRef.current !== target) return;

      hasLoadedOlderRef.current = true;

      const older = batch.messages.slice().reverse();
      if (older.length === 0) {
        olderTokenRef.current = batch.prevBatch;
        setOlderToken(batch.prevBatch);
        return;
      }

      const existingIds = new Set(messagesRef.current.map((m) => m.eventId));
      // A deleted row must not push a visible row out of the timeline window.
      const genuinelyNew = older.filter((m) => !existingIds.has(m.eventId) && !cache.isRedacted(target, m.eventId));
      if (genuinelyNew.length === 0) {
        olderTokenRef.current = batch.prevBatch;
        setOlderToken(batch.prevBatch);
        return;
      }

      let combined = [...genuinelyNew, ...messagesRef.current];
      combined.sort((a, b) => a.timestamp - b.timestamp);

      let nextAtLatest = isAtLatestRef.current;
      const window = trimTimelineWindow(combined, WINDOW_SIZE, "oldest");
      if (window.length < combined.length) {
        combined = window;
        nextAtLatest = false;
      }

      commit(combined, batch.prevBatch, nextAtLatest);
      primeAvatarsFromMessagesRef.current(combined);
    } catch (e) {
      console.error("[useMessages] loadOlder error:", e);
    } finally {
      if (activeRoomIdRef.current === target) {
        setLoadingOlder(false);
      }
      loadingLockRef.current = false;
    }
  }, [roomId, cache, commit]);

  /* ================================================================ */
  /*  jumpToRecent                                                     */
  /* ================================================================ */

  const jumpToRecent = useCallback(async () => {
    if (!roomId) return;
    const target = roomId;
    loadingLockRef.current = true;

    try {
      const batch = await fetchLatest(target);
      if (!batch || activeRoomIdRef.current !== target) return;

      const msgs = batch.messages;
      setLatestCursor({ roomId: target, eventId: batch.latestEventId });
      commit(msgs, batch.prevBatch, true);
      primeAvatarsFromMessagesRef.current(msgs);
      hasLoadedOlderRef.current = false;
      cache.put(target, {
        messages: msgs,
        olderToken: batch.prevBatch,
        isAtLatest: true,
      }, batch.request, batch.latestEventId);
      setPendingRecentCount(0);
    } catch (e) {
      console.error("[useMessages] jumpToRecent error:", e);
    } finally {
      loadingLockRef.current = false;
    }
  }, [roomId, cache, commit, fetchLatest]);

  /* ================================================================ */
  /*  loadNewer — reload latest window when scrolled back              */
  /* ================================================================ */

  const loadNewer = useCallback(async () => {
    if (!roomId || isAtLatestRef.current || loadingLockRef.current) return;
    await jumpToRecent();
  }, [roomId, jumpToRecent]);

  /* ================================================================ */
  /*  refresh (after sending a message)                                */
  /* ================================================================ */

  const refresh = useCallback(async () => {
    if (!roomId) return;
    const target = roomId;
    cache.forgetPendingPages(target);

    try {
      const batch = await getMessages({
        roomId: target,
        from: null,
        limit: PAGE_SIZE,
      });
      if (activeRoomIdRef.current !== target) return;
      if (!isAtLatestRef.current) return;

      setLatestCursor({ roomId: target, eventId: batch.latestEventId ?? null });
      const updates = cache.withoutRedacted(target, batch.messages);
      const combined = mergeTimelineUpdates(messagesRef.current, updates.slice().reverse());

      commit(combined, batch.prevBatch, true);
      primeAvatarsFromMessagesRef.current(combined);
    } catch (e) {
      console.error("[useMessages] refresh error:", e);
    }
  }, [roomId, cache, commit]);

  useEffect(() => {
    const previous = previousIgnoredUsers.current;
    previousIgnoredUsers.current = ignoredUsers;
    const unignored = [...previous].some((id) => !ignoredUsers.has(id));
    if (unignored) cache.invalidateSnapshots();
    if ((unignored || ignoredUsers.size > previous.size) && isAtLatestRef.current) void refresh();
  }, [ignoredUsers, cache, refresh]);

  // Restoring keys must also retry the timeline: undecryptable events may have
  // been omitted from an earlier fetch and cached as an empty room.
  useEffect(() => {
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout>;
    const unlisten = listen<string[] | null>("encryption-keys-received", (event) => {
      const rooms = event.payload;
      cache.invalidateSnapshots(rooms);
      if (!roomId || (rooms && !rooms.includes(roomId))) return;
      clearTimeout(timer);
      const retry = async () => {
        if (cancelled || activeRoomIdRef.current !== roomId) return;
        if (initialFetchingRef.current || loadingLockRef.current) {
          timer = setTimeout(() => void retry(), 500);
          return;
        }
        const atLatest = isAtLatestRef.current;
        const snapshot = messagesRef.current;
        const anchor = [...snapshot].reverse().find((message) => !message.eventId.startsWith("local:"));
        try {
          const batch = atLatest || !anchor
            ? await getMessages({ roomId, from: null, limit: INITIAL_LOAD_SIZE })
            : await getMessagesAroundEvent({ roomId, eventId: anchor.eventId });
          if (cancelled || activeRoomIdRef.current !== roomId || isAtLatestRef.current !== atLatest) return;
          if (atLatest) setLatestCursor({ roomId, eventId: batch.latestEventId ?? null });
          const recovered = cache.withoutRedacted(roomId, batch.messages).filter((message) => atLatest || snapshot.length === 0
            || (message.timestamp >= snapshot[0].timestamp && message.timestamp <= snapshot[snapshot.length - 1].timestamp));
          const combined = mergeTimelineUpdates(messagesRef.current, recovered);
          commit(combined, snapshot.length === 0 ? batch.prevBatch : olderTokenRef.current, atLatest);
          primeAvatarsFromMessagesRef.current(recovered);
        } catch (error) {
          console.error("[useMessages] could not refresh restored history:", error);
        }
      };
      timer = setTimeout(() => void retry(), 500);
    });
    return () => {
      cancelled = true;
      clearTimeout(timer);
      void unlisten.then((stop) => stop());
    };
  }, [roomId, cache, commit]);

  // A successful local delete can precede its sync echo, even across rooms.
  const removeMessageById = useCallback((eventId: string) => {
    if (roomId) cache.redact(roomId, eventId);
  }, [cache, roomId]);

  const addOptimisticMessage = useCallback((msg: Message) => {
    if (activeRoomIdRef.current) cache.forgetPendingPages(activeRoomIdRef.current);
    setMessages((prev) => {
      let next = [...prev, msg];
      if (next.length >= 2 && next[next.length - 2].timestamp > msg.timestamp) {
        next = next.slice().sort((a, b) => a.timestamp - b.timestamp);
      }
      const window = trimTimelineWindow(next, WINDOW_SIZE, "latest");
      if (window !== next) {
        const retained = new Set(window.map((message) => message.eventId));
        next.filter((message) => !retained.has(message.eventId)).forEach(revokeLocalPreviewIfNeeded);
        next = window;
      }
      messagesRef.current = next;
      return next;
    });
  }, [cache]);

  const patchMessage = useCallback((eventId: string, patch: Partial<Message>) => {
    setMessages((prev) => {
      const idx = prev.findIndex((m) => m.eventId === eventId);
      if (idx === -1) return prev;
      const next = prev.slice();
      const old = next[idx];
      if (patch.imageMediaRequest != null && old.localImagePreviewObjectUrl) {
        revokeLocalPreviewIfNeeded(old);
      }
      let merged = patch;
      if (
        patch.localFileUpload &&
        patch.localFileUpload.phase !== "failed"
      ) {
        const prevProg = old.localFileUpload?.progress ?? 0;
        const nextProg = patch.localFileUpload.progress ?? prevProg;
        merged = {
          ...patch,
          localFileUpload: {
            ...patch.localFileUpload,
            progress: Math.max(prevProg, nextProg),
          },
        };
      }
      next[idx] = { ...old, ...merged };
      messagesRef.current = next;
      return next;
    });
  }, []);

  const replaceMessageEventId = useCallback(
    (oldId: string, newId: string, patch?: Partial<Message>) => {
      setMessages((prev) => {
        const idx = prev.findIndex((m) => m.eventId === oldId);
        if (idx === -1) return prev;
        let next: Message[];
        const alreadySynced = oldId !== newId && prev.some((message) => message.eventId === newId);
        if (alreadySynced || (roomId && cache.isRedacted(roomId, newId))) {
          revokeLocalPreviewIfNeeded(prev[idx]);
          next = prev.filter((message) => message.eventId !== oldId);
        } else {
          next = prev.slice();
          next[idx] = { ...next[idx], ...patch, eventId: newId };
        }
        messagesRef.current = next;
        return next;
      });
    },
    [cache, roomId],
  );

  const patchMessageByUploadId = useCallback((uploadId: string, patch: Partial<Message>) => {
    setMessages((prev) => {
      const idx = prev.findIndex((m) => m.localPipelineUploadId === uploadId);
      if (idx === -1) return prev;
      const next = prev.slice();
      const old = next[idx];
      if (patch.imageMediaRequest != null && old.localImagePreviewObjectUrl) {
        revokeLocalPreviewIfNeeded(old);
      }
      let merged = patch;
      if (
        patch.localFileUpload &&
        patch.localFileUpload.phase !== "failed"
      ) {
        const prevProg = old.localFileUpload?.progress ?? 0;
        const nextProg = patch.localFileUpload.progress ?? prevProg;
        merged = {
          ...patch,
          localFileUpload: {
            ...patch.localFileUpload,
            progress: Math.max(prevProg, nextProg),
          },
        };
      }
      next[idx] = { ...old, ...merged };
      messagesRef.current = next;
      return next;
    });
  }, []);

  /* ================================================================ */
  /*  Load a window around a specific event (e.g. jump to pinned)      */
  /* ================================================================ */

  const loadMessagesAroundEvent = useCallback(
    async (eventId: string, signal?: AbortSignal) => {
      if (!roomId) return;
      const target = roomId;
      const request = Symbol();
      contextRequestRef.current = request;
      loadingLockRef.current = true;
      setLoadingOlder(true);
      try {
        const batch = await getMessagesAroundEvent({
          roomId: target,
          eventId,
        });
        if (contextRequestRef.current !== request || signal?.aborted) return;
        hasLoadedOlderRef.current = true;
        const msgs = batch.messages.slice().reverse();
        commit(msgs, batch.prevBatch, false);
        primeAvatarsFromMessagesRef.current(msgs);
        setPendingRecentCount(0);
      } catch (e) {
        console.error("[useMessages] loadMessagesAroundEvent error:", e);
      } finally {
        if (contextRequestRef.current === request) {
          contextRequestRef.current = null;
          setLoadingOlder(false);
          loadingLockRef.current = false;
        }
      }
    },
    [roomId, commit],
  );

  /* ================================================================ */
  /*  Return                                                           */
  /* ================================================================ */

  const hasOlder = olderToken !== null;
  const showJumpToRecent = !isAtLatest || pendingRecentCount > 0;
  const project = useMessageProjection(roomId);
  const visibleMessages = useMemo(
    () => projectMessages(project(messages), ignoredUsers, ignoreListRevision),
    [messages, ignoredUsers, ignoreListRevision, project],
  );

  return {
    messages: visibleMessages,
    // A trimmed or contextual window may have a gap between it and the live tail.
    searchHistoryCursor: latestPageRequestedAt.current > 0 && latestCursor.roomId === roomId
      && isAtLatest && messages.length < WINDOW_SIZE ? olderToken : undefined,
    latestEventId: latestCursor.roomId === roomId ? latestCursor.eventId : null,
    latestPageRequestedAt: latestPageRequestedAt.current,
    loadOlder,
    loadNewer,
    hasOlder,
    isAtLatest,
    loadingOlder,
    initialLoading: initialLoading || latestCursor.roomId !== roomId,
    initialFetchFinished: initialFetchFinishedFor === roomId,
    hasConfirmedTimeline: latestPageRequestedAt.current > 0 && latestCursor.roomId === roomId,
    pendingRecentCount,
    showJumpToRecent,
    jumpToRecent,
    refresh,
    removeMessageById,
    addOptimisticMessage,
    patchMessage,
    replaceMessageEventId,
    patchMessageByUploadId,
    loadMessagesAroundEvent,
  };
}
