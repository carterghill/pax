import type { Message } from "../../../types/matrix";
import type { RoomThread } from "./roomThreads";

export interface Position { eventId: string; timestamp: number }
export interface ThreadActivity extends Position { rootId: string }
export interface ReceiptPosition { rootId: string | null; eventId: string; timestamp: number | null }
interface ThreadState { latest?: Position; read?: Position }
interface RoomState { through?: Position; threads: Map<string, ThreadState> }

function newer(a: Position, b?: Position) {
  return !b || (a.eventId !== b.eventId && (a.timestamp > b.timestamp ||
    (a.timestamp === b.timestamp && a.eventId.localeCompare(b.eventId) > 0)));
}

export function lastReply(replies: readonly Message[], userId: string): Message | undefined {
  for (let i = replies.length - 1; i >= 0; --i) {
    const m = replies[i];
    if (m.sender !== userId && !m.historyRoomId && !m.eventId.startsWith("local:")) return m;
  }
}

// A bundled latest reply can be outside the loaded page. Only trust a bundle
// with a known sender, since it can also describe our own latest message.
export function threadActivity(
  threads: ReadonlyMap<string, RoomThread>, replies: ReadonlyMap<string, Message[]>,
  userId: string, ignored: ReadonlySet<string>,
) {
  const activity: ThreadActivity[] = [];
  for (const [rootId, { root }] of threads) {
    const latest = lastReply(replies.get(rootId) ?? [], userId);
    if (latest) activity.push({ rootId, eventId: latest.eventId, timestamp: latest.timestamp });
    const summary = root.threadSummary;
    if (summary?.latestSender && summary.latestSender !== userId && !ignored.has(summary.latestSender)
      && summary.latestEventId && summary.latestTimestamp != null && !root.historyRoomId) {
      activity.push({ rootId, eventId: summary.latestEventId, timestamp: summary.latestTimestamp });
    }
  }
  return activity;
}

// A room's main receipt is intentionally absent here. Only a receipt for the
// root or an explicit room-wide read can cover a collapsed reply.
export class ThreadReads {
  private rooms = new Map<string, RoomState>();
  private unread = new Map<string, ReadonlySet<string>>();
  private listeners = new Set<() => void>();
  private empty = new Set<string>();
  private key: string;
  constructor(userId: string, privateStorage?: Storage) {
    this.key = "pax_thread_reads_v1:" + userId;
    this.storage = privateStorage;
    try {
      for (const [id, through, entries] of JSON.parse(privateStorage?.getItem(this.key) ?? "[]")) {
        this.rooms.set(id, { through, threads: new Map(entries) });
        this.update(id, false);
      }
    } catch { this.rooms.clear(); this.unread.clear(); }
  }
  private storage?: Storage;
  subscribe = (notify: () => void) => {
    this.listeners.add(notify);
    return () => { this.listeners.delete(notify); };
  };
  snapshot = (room: string) => this.unread.get(room) ?? this.empty;
  roomIds() { return [...this.rooms.keys()]; }
  // Capture the actual replies before sending a read-all. A reply that
  // arrives while the request is in flight must still get an indicator.
  unreadPositions(id: string) {
    const positions: ThreadActivity[] = [];
    for (const rootId of this.snapshot(id)) {
      const latest = this.rooms.get(id)?.threads.get(rootId)?.latest;
      if (latest) positions.push({ rootId, ...latest });
    }
    return positions;
  }
  private room(id: string): RoomState {
    let room = this.rooms.get(id);
    if (!room) this.rooms.set(id, room = { threads: new Map() });
    return room;
  }
  private update(id: string, save = true) {
    const room = this.room(id);
    const unread = new Set<string>();
    for (const [root, { latest, read }] of room.threads) {
      if (latest && newer(latest, read) && newer(latest, room.through)) unread.add(root);
    }
    const previous = this.snapshot(id);
    if (previous.size !== unread.size || [...previous].some(root => !unread.has(root))) {
      this.unread.set(id, unread);
      for (const notify of this.listeners) notify();
    }
    if (save) {
      try {
        this.storage?.setItem(this.key, JSON.stringify([...this.rooms].map(([key, value]) =>
          [key, value.through, [...value.threads]])));
      } catch { /* Receipt sync still works if storage is full. */ }
    }
  }
  observe(id: string, activity: ThreadActivity[]) {
    if (!activity.length) return;
    const room = this.room(id);
    let changed = false;
    for (const { rootId, eventId, timestamp } of activity) {
      const entry = room.threads.get(rootId) ?? {};
      const latest = { eventId, timestamp };
      if (!newer(latest, room.through) || !newer(latest, entry.latest) || !newer(latest, entry.read)) continue;
      room.threads.set(rootId, { ...entry, latest });
      changed = true;
    }
    if (changed) this.update(id);
  }
  acknowledge(id: string, positions: ReceiptPosition[]) {
    const room = this.room(id);
    let changed = false;
    for (const { rootId, eventId, timestamp } of positions) {
      const entry = rootId ? room.threads.get(rootId) : undefined;
      const time = entry?.latest?.eventId === eventId ? entry.latest.timestamp : timestamp;
      if (time == null) continue;
      const read = { eventId, timestamp: time };
      if (rootId) {
        if (!newer(read, entry?.read) || !newer(read, room.through)) continue;
        room.threads.set(rootId, { ...entry, read });
      } else {
        if (!newer(read, room.through)) continue;
        room.through = read;
        for (const [root, state] of room.threads) {
          if ((!state.latest || !newer(state.latest, read)) && (!state.read || !newer(state.read, read))) {
            room.threads.delete(root);
          }
        }
      }
      changed = true;
    }
    if (changed) this.update(id);
  }
  remove(roomId: string, eventId: string) {
    const room = this.rooms.get(roomId);
    if (!room) return;
    let changed = room.threads.delete(eventId);
    for (const [root, entry] of room.threads) {
      if (entry.latest?.eventId === eventId) {
        room.threads.set(root, { read: entry.read });
        changed = true;
      }
    }
    if (changed) this.update(roomId);
  }
}

// A native thread receipt must point at an actual m.thread event. Ordinary
// replies grouped by Pax are acknowledged locally only.
export function receiptTargets(
  timeline: readonly Message[], scope: string | undefined, atTail: boolean,
  latestEventId: string | null | undefined, readThrough: string | null,
  viewed: string | null,
) {
  const drawer = scope && scope !== "main";
  if (!scope) return { eventId: atTail ? latestEventId ?? readThrough : viewed };
  const end = atTail ? timeline.length : viewed ? timeline.findIndex(m => m.eventId === viewed) + 1 : 0;
  const entries = timeline.slice(0, end).reverse().filter(m => !m.eventId.startsWith("local:") && !m.historyRoomId);
  if (!drawer) {
    const eventId = entries.find(m => !m.threadRootId)?.eventId ?? null;
    return { eventId };
  }
  const last = entries[0];
  return {
    eventId: entries.find(m => m.threadRootId === scope)?.eventId ?? null,
    local: last && { eventId: last.eventId, timestamp: last.timestamp },
  };
}
