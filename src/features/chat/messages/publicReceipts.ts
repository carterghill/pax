import type { Message } from "../../../types/matrix";

export interface PublicReceipt {
  readerId: string;
  eventId: string;
  threadId: string | null;
}

// The main timeline and each drawer have their own view. Legacy receipts
// apply wherever their target is actually shown.
function eligible(m: Message, rootId: string | null) {
  return m.eventId.startsWith("$") && !m.historyRoomId
    && !m.membershipNotice && !m.directCallNotice && !m.decryptionFailed
    && (!m.threadRootId || m.threadRootId === rootId);
}

export function receiptEventIds(messages: readonly Message[], rootId: string | null) {
  return messages.filter(m => eligible(m, rootId)).map(m => m.eventId);
}

export type DmStatus = "Delivered" | "Read";

// A peer can acknowledge an incoming row. Walk back to the last outgoing
// message it covers, keeping just one marker for newer confirmed sends.
export function dmStatuses(
  messages: readonly Message[], rootId: string | null, self: string, peer: string,
  readers: ReadonlyMap<string, readonly string[]>,
) {
  const statuses = new Map<string, DmStatus>();
  let read = false;
  for (let i = messages.length - 1; i >= 0; i--) {
    const message = messages[i];
    if (!eligible(message, rootId)) continue;
    const { eventId, sender } = message;
    if (readers.get(eventId)?.includes(peer)) read = true;
    if (sender !== self) continue;
    if (read) {
      statuses.set(eventId, "Read");
      break;
    }
    if (!statuses.size) statuses.set(eventId, "Delivered");
  }
  return statuses;
}

export class PublicReadPositions {
  private unthreaded = new Map<string, string>();
  private scoped = new Map<string, string>();

  // A delayed page lookup can fill missing positions but must never restore
  // an older marker after a live update, even if the new target is offscreen.
  apply(receipts: PublicReceipt[], rootId: string | null, snapshot = false) {
    let changed = false;
    for (const { readerId, eventId, threadId } of receipts) {
      if (threadId !== null && threadId !== (rootId ?? "main")) continue;
      const positions = threadId === null ? this.unthreaded : this.scoped;
      if (positions.get(readerId) === eventId || (snapshot && positions.has(readerId))) continue;
      positions.set(readerId, eventId);
      changed = true;
    }
    return changed;
  }

  // Show a person once, at the furthest acknowledged message in display
  // order. Receipt timestamps describe when they read, not how far they got.
  byMessage(eventIds: string[], self: string, ignored: ReadonlySet<string>) {
    const order = new Map(eventIds.map((id, index) => [id, index]));
    const latest = new Map<string, number>();
    for (const positions of [this.unthreaded, this.scoped]) {
      for (const [reader, id] of positions) {
        const index = order.get(id);
        if (index === undefined || reader === self || ignored.has(reader)) continue;
        if (index > (latest.get(reader) ?? -1)) latest.set(reader, index);
      }
    }
    const grouped = new Map<string, string[]>();
    for (const [reader, index] of latest) {
      const event = eventIds[index];
      const readers = grouped.get(event) ?? [];
      readers.push(reader);
      grouped.set(event, readers);
    }
    for (const readers of grouped.values()) readers.sort();
    return grouped;
  }
}
