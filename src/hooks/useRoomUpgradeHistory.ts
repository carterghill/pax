import { useCallback, useLayoutEffect, useMemo, useRef, useState } from "react";
import { getMessages, getMessagesAroundEvent } from "../features/chat/api";
import type { Message } from "../types/matrix";
import { useMessageProjection } from "./useMessages";
import { useIgnoredUsers } from "../context/IgnoredUsersContext";
import { projectMessages } from "../features/chat/messages/ignoredUsers";
import { moveHistoryWindow, type HistoryCursor, type HistoryWindow } from "./upgradeHistoryWindow";

const NO_ROOMS: string[] = [];
const PAGE_SIZE = 40;
const EMPTY: HistoryWindow = { pages: [], newer: [] };

export function useRoomUpgradeHistory(
  roomId: string | null,
  predecessorIds: string[] = NO_ROOMS,
) {
  const { userIds: ignoredUsers, revision: ignoreListRevision } = useIgnoredUsers();
  const chain = JSON.stringify([roomId, ...predecessorIds]);
  const [history, setHistory] = useState({ chain, historyWindow: EMPTY });
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const activeRequest = useRef<symbol | null>(null);
  const reset = useCallback(() => {
    activeRequest.current = null;
    setHistory({ chain, historyWindow: EMPTY });
    setLoading(false);
    setError(null);
  }, [chain]);

  useLayoutEffect(() => {
    reset();
    return () => { activeRequest.current = null; };
  }, [reset]);

  const project = useMessageProjection(predecessorIds);
  const historyWindow = history.chain === chain ? history.historyWindow : EMPTY;
  const first = historyWindow.pages[0];
  const nextRoom = first?.olderToken ? first.source
    : predecessorIds[first ? predecessorIds.indexOf(first.source) + 1 : 0];
  const load = useCallback(async (cursor: HistoryCursor, direction: "older" | "newer" | "around", signal?: AbortSignal) => {
    if (!roomId || (direction !== "around" && activeRequest.current)) return;
    const { source, eventId, from } = cursor;
    const request = Symbol();
    activeRequest.current = request;
    setLoading(true);
    setError(null);
    try {
      const result = eventId
        ? await getMessagesAroundEvent({ roomId: source, eventId })
        : await getMessages({ roomId: source, from, limit: PAGE_SIZE });
      if (activeRequest.current !== request || signal?.aborted) return;
      const page = {
        ...cursor,
        olderToken: result.prevBatch === from ? null : result.prevBatch,
        messages: result.messages.slice().reverse().map(message => ({ ...message, historyRoomId: source })),
      };
      setHistory(current => ({
        chain, historyWindow: moveHistoryWindow(current.chain === chain ? current.historyWindow : EMPTY, page, direction),
      }));
    } catch {
      if (activeRequest.current === request) {
        setError("Earlier messages couldn’t be loaded. Try again.");
      }
    } finally {
      if (activeRequest.current === request) {
        activeRequest.current = null;
        setLoading(false);
      }
    }
  }, [roomId, chain]);

  const loadOlder = useCallback(() => {
    if (nextRoom) void load({ source: nextRoom, from: first?.olderToken ?? null }, "older");
  }, [load, nextRoom, first]);

  const loadNewer = useCallback(() => {
    const cursor = historyWindow.newer[historyWindow.newer.length - 1];
    if (cursor) void load(cursor, "newer");
  }, [load, historyWindow.newer]);

  const loadAround = useCallback(async (source: string, eventId: string, signal?: AbortSignal) => {
    if (predecessorIds.includes(source)) await load({ source, from: null, eventId }, "around", signal);
  }, [load, predecessorIds]);

  const messages = useMemo(() => {
    const byId = new Map<string, Message>();
    for (const page of historyWindow.pages) {
      for (const message of project(page.messages, page.source)) byId.set(message.eventId, message);
    }
    return projectMessages([...byId.values()], ignoredUsers, ignoreListRevision);
  }, [project, historyWindow.pages, ignoredUsers, ignoreListRevision]);
  return {
    messages, hasOlder: !!nextRoom, hasNewer: !!historyWindow.newer.length,
    loadOlder, loadNewer, loadAround, reset, loading, error,
  };
}
