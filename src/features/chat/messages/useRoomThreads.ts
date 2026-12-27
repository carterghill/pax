import { useEffect, useMemo, useState } from "react";
import { useMessageProjection } from "../../../hooks/useMessages";
import { getRoomMessage } from "../api";
import type { Message, RssProvider } from "../../../types/matrix";
import type { RoomFeedSubscription } from "../../rss/api";
import { useIgnoredUsers } from "../../../context/IgnoredUsersContext";
import { rssArticleCandidate } from "./rssArticle";
import { partitionRoomTimeline, type RoomThread } from "./roomThreads";

const empty = new Map<string, Message | null>();

export function useRoomThreads(
  roomId: string | null,
  provider: RssProvider | undefined,
  messages: Message[],
  subscriptions?: readonly RoomFeedSubscription[],
) {
  const { userIds: ignoredUsers, revision } = useIgnoredUsers();
  const key = roomId ? JSON.stringify([roomId, provider?.botUserId, revision]) : null;
  const [loaded, setLoaded] = useState<{ key: string; messages: Map<string, Message | null> } | null>(null);
  const extraMessages = loaded?.key === key ? loaded.messages : empty;

  const needed = useMemo(() => {
    const byId = new Set(messages.map((message) => message.eventId));
    const missingIds = new Set<string>();
    for (const message of messages) {
      const id = message.threadRootId ?? (provider ? message.replyTo?.eventId : undefined);
      if (id && !byId.has(id)) missingIds.add(id);
    }
    return missingIds;
  }, [messages, provider]);
  // Drop roots (including negative lookups) when the last referencing reply
  // leaves the timeline. An open drawer retains its own root.
  useEffect(() => {
    setLoaded(previous => {
      if (!previous || previous.key !== key) return null;
      if ([...previous.messages.keys()].every(id => needed.has(id))) return previous;
      return { key, messages: new Map([...previous.messages].filter(([id]) => needed.has(id))) };
    });
  }, [key, needed]);
  const missing = key ? [...needed].filter(id => !extraMessages.has(id)).slice(0, 4) : [];

  // Replies and their roots can end up in separate timeline pages.
  const lookup = JSON.stringify(missing);
  useEffect(() => {
    const eventIds = JSON.parse(lookup) as string[];
    if (!roomId || !key || eventIds.length === 0) return;
    let disposed = false;
    void Promise.all(eventIds.map(async (eventId) => (
      [eventId, await getRoomMessage({ roomId, eventId }).catch(() => null)] as const
    ))).then((found) => {
      if (disposed) return;
      setLoaded((previous) => {
        const next = new Map(previous?.key === key ? previous.messages : []);
        for (const [id, message] of found) {
          if (!next.has(id)) next.set(id, message);
        }
        return { key, messages: next };
      });
    });
    return () => { disposed = true; };
  }, [key, lookup, roomId]);

  const project = useMessageProjection(roomId);
  return useMemo(() => {
    const articles = new Map<string, RoomThread>();
    const roots = new Map<string, Message>();
    const loadedRoots = [...extraMessages.values()].filter((m): m is Message => m !== null);
    for (const message of project(loadedRoots)) {
      if (!ignoredUsers.has(message.sender)) roots.set(message.eventId, message);
    }
    if (provider) {
      const add = (root: Message) => {
        const article = ignoredUsers.has(root.sender) ? null : rssArticleCandidate(root, provider, subscriptions);
        if (article) articles.set(root.eventId, { root, article });
        else articles.delete(root.eventId);
      };
      for (const root of roots.values()) add(root);
      for (const message of messages) add(message);
    }
    return { resolving: missing.length > 0, ...partitionRoomTimeline(messages, articles, roots) };
  }, [project, extraMessages, ignoredUsers, messages, provider, subscriptions, missing.length]);
}
