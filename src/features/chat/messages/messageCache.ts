import type { Message } from "../../../types/matrix";

const MAX_ROOMS = 10;

interface RoomSnapshot {
  messages: Message[];
  olderToken: string | null;
  isAtLatest: boolean;
}

function cloneSnapshot(snapshot: RoomSnapshot): RoomSnapshot {
  return {
    ...snapshot,
    messages: snapshot.messages.map((message) => ({
      ...message,
      reactions: message.reactions?.map((reaction) => ({ ...reaction })),
    })),
  };
}

type RedactionListener = (roomId: string, eventId: string) => void;

export class MessageCache {
  private snapshots = new Map<string, RoomSnapshot>();
  // Only retain IDs for the session. History requests can outlive a snapshot
  // or return stale events after a key restore or a room switch.
  private redacted = new Map<string, Set<string>>();
  private listeners = new Set<RedactionListener>();

  subscribe(listener: RedactionListener) {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  }

  redact(roomId: string, eventId: string) {
    let ids = this.redacted.get(roomId);
    if (!ids) {
      ids = new Set();
      this.redacted.set(roomId, ids);
    }
    if (ids.has(eventId)) return;
    ids.add(eventId);

    const cached = this.snapshots.get(roomId);
    if (cached) cached.messages = cached.messages.filter((m) => m.eventId !== eventId);
    for (const listener of this.listeners) listener(roomId, eventId);
  }

  isRedacted(roomId: string, eventId: string) {
    return this.redacted.get(roomId)?.has(eventId) ?? false;
  }

  withoutRedacted(roomId: string, messages: Message[]) {
    const ids = this.redacted.get(roomId);
    if (!ids || !messages.some((message) => ids.has(message.eventId))) return messages;
    return messages.filter((message) => !ids.has(message.eventId));
  }

  get(roomId: string) {
    const snapshot = this.snapshots.get(roomId);
    if (!snapshot) return undefined;
    this.snapshots.delete(roomId);
    this.snapshots.set(roomId, snapshot);
    return cloneSnapshot(snapshot);
  }

  put(roomId: string, snapshot: RoomSnapshot) {
    this.snapshots.delete(roomId);
    this.snapshots.set(roomId, cloneSnapshot({
      ...snapshot,
      messages: this.withoutRedacted(roomId, snapshot.messages),
    }));
    if (this.snapshots.size > MAX_ROOMS) {
      const oldest = this.snapshots.keys().next().value;
      if (oldest !== undefined) this.snapshots.delete(oldest);
    }
  }

  invalidateSnapshots(rooms?: string[] | null) {
    if (rooms) {
      for (const roomId of rooms) this.snapshots.delete(roomId);
    } else {
      this.snapshots.clear();
    }
  }
}
