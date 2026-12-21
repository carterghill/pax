import { useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getSendPublicReceipts } from "../utils/readReceiptPrefs";
import {
  androidMessageNotifications,
  canReadVisibleRoom,
  dismissAndroidRoomNotifications,
} from "../utils/androidMessageNotifications";
import type { Message } from "../types/matrix";
import { useThreadInbox } from "../context/ThreadReadsContext";
import type { Position } from "../features/chat/messages/threadReads";

export interface ReadReceiptTrigger {
  /** Latest event covered by the visible timeline, including grouped call signals. */
  readonly readThroughEventId: string | null;
  readonly timeline: readonly Message[];
  readonly readingTail: boolean;
  readonly threadId?: string;
  readonly localReply?: Position;
  readonly latestPageRequestedAt: number;
  /** An unavailable message needs explicit acknowledgement before advancing. */
  readonly blocked?: boolean;
  /** Acknowledging a gap must never broadcast a public read receipt. */
  readonly privateOnly?: boolean;
  readonly alreadyAcknowledgedEventId?: string | null;
}

export function useReadReceiptSender(
  roomId: string | null,
  { readThroughEventId, timeline, readingTail, latestPageRequestedAt, blocked, privateOnly, alreadyAcknowledgedEventId, threadId, localReply }: ReadReceiptTrigger,
  userId: string | null,
): void {
  const { store } = useThreadInbox();
  const localEvent = localReply?.eventId;
  const localTime = localReply?.timestamp;
  const sentRef = useRef<{ roomId: string | null; eventId: string | null }>({
    roomId: null,
    eventId: null,
  });
  const timelineRef = useRef(timeline);
  timelineRef.current = timeline;

  useEffect(() => {
    sentRef.current = { roomId, eventId: null };
  }, [roomId, userId, threadId]);

  useEffect(() => {
    if (!roomId || !userId || blocked || (!readThroughEventId && !localEvent)) return;
    if (readThroughEventId && readThroughEventId === alreadyAcknowledgedEventId) {
      const dismissStale = () => {
        if (!threadId && canReadVisibleRoom()) {
          dismissAndroidRoomNotifications([roomId], Date.now());
        }
      };
      dismissStale();
      window.addEventListener("focus", dismissStale);
      window.addEventListener("pax-android-focus", dismissStale);
      document.addEventListener("visibilitychange", dismissStale);
      return () => {
        window.removeEventListener("focus", dismissStale);
        window.removeEventListener("pax-android-focus", dismissStale);
        document.removeEventListener("visibilitychange", dismissStale);
      };
    }

    let disposed = false;
    let sending = false;
    let retry: ReturnType<typeof setTimeout> | undefined;
    let retryDelay = 1000;
    const sendReceipt = () => {
      const android = androidMessageNotifications();
      if (!canReadVisibleRoom()) return;
      if (sending) return;
      const acknowledgeDrawer = () => {
        if (threadId && threadId !== "main" && localEvent && localTime != null) {
          store.acknowledge(roomId, [{ rootId: threadId, eventId: localEvent, timestamp: localTime }]);
        }
      };
      if (!readThroughEventId || (sentRef.current.roomId === roomId && sentRef.current.eventId === readThroughEventId)) {
        acknowledgeDrawer();
        return;
      }

      sending = true;
      const entries = timelineRef.current;
      void invoke("send_room_read_receipt", {
        roomId,
        expectedUserId: userId,
        threadId,
        eventId: readThroughEventId,
        atLatest: readingTail,
        asPublic: !privateOnly && getSendPublicReceipts(),
      }).then(() => {
        acknowledgeDrawer();
        if (!disposed) sentRef.current = { roomId, eventId: readThroughEventId };
        if (!android?.dismissReadMessages) return;
        const end = readingTail ? entries.length : entries.findIndex((m) => m.eventId === readThroughEventId) + 1;
        const covered = entries.slice(0, end).filter((m) => !m.historyRoomId).map((m) => m.eventId);
        android.dismissReadMessages(roomId, JSON.stringify([...covered, readThroughEventId]), readingTail && !threadId ? latestPageRequestedAt : 0);
      }, (error) => {
        sending = false;
        if (!disposed) {
          clearTimeout(retry);
          retry = setTimeout(sendReceipt, retryDelay);
          retryDelay = Math.min(30_000, retryDelay * 2);
        }
        console.warn("[useReadReceiptSender] invoke failed:", error);
      });
    };

    sendReceipt();
    window.addEventListener("focus", sendReceipt);
    window.addEventListener("pax-android-focus", sendReceipt);
    window.addEventListener("online", sendReceipt);
    document.addEventListener("visibilitychange", sendReceipt);
    return () => {
      disposed = true;
      clearTimeout(retry);
      window.removeEventListener("focus", sendReceipt);
      window.removeEventListener("pax-android-focus", sendReceipt);
      window.removeEventListener("online", sendReceipt);
      document.removeEventListener("visibilitychange", sendReceipt);
    };
  }, [roomId, userId, readThroughEventId, readingTail, latestPageRequestedAt, blocked, privateOnly, alreadyAcknowledgedEventId, threadId, localEvent, localTime, store]);
}
