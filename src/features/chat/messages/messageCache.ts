import type { Message, MessageBatch, MessageDisplay, MessageEditPayload } from "../../../types/matrix";

// Copy only replaceable fields, including absent ones, so a text edit clears
// an attachment and undoing that edit restores the entire original display.
function display(source: MessageDisplay) {
  return {
    body: source.body,
    formattedBody: source.formattedBody ?? undefined,
    mentionedUserIds: source.mentionedUserIds ?? undefined,
    mentionsRoom: source.mentionsRoom,
    imageMediaRequest: source.imageMediaRequest ?? undefined,
    imageWidth: source.imageWidth ?? undefined,
    imageHeight: source.imageHeight ?? undefined,
    imageBlurhash: source.imageBlurhash ?? undefined,
    videoMediaRequest: source.videoMediaRequest ?? undefined,
    videoWidth: source.videoWidth ?? undefined,
    videoHeight: source.videoHeight ?? undefined,
    fileMediaRequest: source.fileMediaRequest ?? undefined,
    fileMime: source.fileMime ?? undefined,
    fileDisplayName: source.fileDisplayName ?? undefined,
    unsupportedMatrixMsgtype: source.unsupportedMatrixMsgtype ?? undefined,
  };
}

// Matrix breaks ties between replacements by the lexicographically larger event ID.
function newer(edit: MessageEditPayload, timestamp: number, eventId: string) {
  return edit.editTimestamp > timestamp ||
    (edit.editTimestamp === timestamp && edit.editEventId > eventId);
}

class RoomEdits {
  private byTarget = new Map<string, Map<string, MessageEditPayload>>();
  private targets = new Map<string, string>();

  remember(edit: MessageEditPayload) {
    const { targetEventId, editEventId } = edit;
    if (this.targets.has(editEventId)) return false;
    this.targets.set(editEventId, targetEventId);
    let versions = this.byTarget.get(targetEventId);
    if (!versions) {
      versions = new Map();
      this.byTarget.set(targetEventId, versions);
    }
    versions.set(editEventId, edit);
    return true;
  }

  remove(eventId: string) {
    const target = this.targets.get(eventId);
    if (target) {
      const versions = this.byTarget.get(target);
      versions?.delete(eventId);
      if (!versions?.size) this.byTarget.delete(target);
      this.targets.delete(eventId);
    }
    // Removing the original also discards all its revisions.
    const revisions = this.byTarget.get(eventId);
    if (revisions) {
      for (const id of revisions.keys()) this.targets.delete(id);
      this.byTarget.delete(eventId);
    }
  }

  latest(message: Message) {
    const versions = this.byTarget.get(message.eventId);
    if (!versions) return undefined;
    let latest: MessageEditPayload | undefined;
    for (const edit of versions.values()) {
      if (edit.sender !== message.sender) continue;
      if (!latest || newer(edit, latest.editTimestamp, latest.editEventId)) latest = edit;
    }
    return latest;
  }
}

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
  // Revisions and tombstones outlive individual snapshots. An edit can arrive
  // before its target or on a different history page.
  private edits = new Map<string, RoomEdits>();
  private revisions = new Map<string, number>();
  private changeListeners = new Set<() => void>();
  private redacted = new Map<string, Set<string>>();
  private untagged = new Set<string>();
  private listeners = new Set<RedactionListener>();

  subscribeChanges = (listener: () => void) => {
    this.changeListeners.add(listener);
    return () => { this.changeListeners.delete(listener); };
  };

  revision(roomId: string) {
    return this.revisions.get(roomId) ?? 0;
  }

  private changed(roomId: string) {
    this.revisions.set(roomId, this.revision(roomId) + 1);
    for (const listener of this.changeListeners) listener();
  }

  private remember(edit: MessageEditPayload) {
    const { roomId, targetEventId, editEventId } = edit;
    if (this.isRedacted(roomId, targetEventId) || this.isRedacted(roomId, editEventId)) return false;
    let room = this.edits.get(roomId);
    if (!room) {
      room = new RoomEdits();
      this.edits.set(roomId, room);
    }
    return room.remember(edit);
  }

  edit(payload: MessageEditPayload) {
    if (this.remember(payload)) this.changed(payload.roomId);
  }

  ingest(roomId: string, batch: MessageBatch) {
    for (const id of batch.redactedEventIds ?? []) this.redact(roomId, id);
    let changed = false;
    for (const edit of batch.edits ?? []) {
      if (edit.roomId === roomId && this.remember(edit)) changed = true;
    }
    for (const message of batch.messages) {
      if (!message.edit) continue;
      if (this.remember({
        roomId, targetEventId: message.eventId, sender: message.sender,
        editEventId: message.edit.eventId, editTimestamp: message.edit.timestamp,
        ...display(message),
      })) changed = true;
    }
    if (changed) this.changed(roomId);
    return { ...batch, messages: this.project(roomId, batch.messages) };
  }

  private resolve(roomId: string, message: Message): Message {
    if (message.notice === "server" || message.sticker || message.membershipNotice || message.directCallNotice || message.decryptionFailed) return message;
    const latest = this.edits.get(roomId)?.latest(message);
    const current = message.edit;
    if (current && !this.isRedacted(roomId, current.eventId) &&
        (!latest || !newer(latest, current.timestamp, current.eventId))) return message;
    if (!latest) {
      if (!current) return message;
      return { ...message, ...display(current.original), edited: false, edit: undefined };
    }
    return {
      ...message, ...display(latest), edited: true,
      edit: {
        eventId: latest.editEventId, timestamp: latest.editTimestamp,
        original: current?.original ?? display(message),
      },
    };
  }

  project(roomId: string, messages: Message[]) {
    let visible = this.withoutRedacted(roomId, messages);
    if (this.untagged.has(roomId) && visible.some(m => m.notice === "server")) {
      visible = visible.filter(m => m.notice !== "server");
    }
    let next = visible;
    for (let i = 0; i < visible.length; i++) {
      const resolved = this.resolve(roomId, visible[i]);
      if (resolved === visible[i]) continue;
      if (next === visible) next = visible.slice();
      next[i] = resolved;
    }
    return next;
  }

  subscribe(listener: RedactionListener) {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  }

  serverNoticeTag(roomId: string, tagged: boolean) {
    if (tagged) this.untagged.delete(roomId);
    else this.untagged.add(roomId);
    const cached = this.snapshots.get(roomId);
    if (cached) cached.messages = this.project(roomId, cached.messages);
    this.changed(roomId);
  }

  redact(roomId: string, eventId: string) {
    let ids = this.redacted.get(roomId);
    if (!ids) {
      ids = new Set();
      this.redacted.set(roomId, ids);
    }
    if (ids.has(eventId)) return;
    ids.add(eventId);

    this.edits.get(roomId)?.remove(eventId);
    const cached = this.snapshots.get(roomId);
    if (cached) cached.messages = this.project(roomId, cached.messages);
    this.changed(roomId);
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
    return cloneSnapshot({ ...snapshot, messages: this.project(roomId, snapshot.messages) });
  }

  put(roomId: string, snapshot: RoomSnapshot) {
    this.snapshots.delete(roomId);
    this.snapshots.set(roomId, cloneSnapshot({
      ...snapshot,
      messages: this.project(roomId, snapshot.messages),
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

export let sessionCache = new MessageCache();

export function clearMessageCache() {
  // Pending requests from the old account can only write to its old cache.
  sessionCache = new MessageCache();
}
