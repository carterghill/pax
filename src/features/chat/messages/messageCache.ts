import type {
  Message, MessageBatch, MessageDisplay, MessageEditPayload, MessageReaction, MessageReactionPayload,
} from "../../../types/matrix";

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
    videoThumbnailRequest: source.videoThumbnailRequest ?? undefined,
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

// Both edits and reactions can arrive before their target. A redaction only
// supplies the relation's event ID, so keep the reverse lookup as well.
// The reverse index already deduplicates event IDs. Most targets have only
// one relation, so avoid another hash table per target.
class RoomRelations<T> {
  protected byTarget = new Map<string, T[]>();
  private readonly eventId: (event: T) => string;
  protected targets = new Map<string, string>();

  constructor(eventId: (event: T) => string) {
    this.eventId = eventId;
  }

  remember(targetId: string, event: T) {
    const eventId = this.eventId(event);
    if (this.targets.has(eventId)) return false;
    this.targets.set(eventId, targetId);
    const events = this.byTarget.get(targetId);
    if (events) events.push(event);
    else this.byTarget.set(targetId, [event]);
    return true;
  }

  remove(eventId: string) {
    const target = this.targets.get(eventId);
    if (target) {
      const events = this.byTarget.get(target);
      if (events) {
        const index = events.findIndex(event => this.eventId(event) === eventId);
        if (index !== -1) events.splice(index, 1);
        if (!events.length) this.byTarget.delete(target);
      }
      this.targets.delete(eventId);
    }
    // Removing the original also discards its relations.
    const children = this.byTarget.get(eventId);
    if (children) {
      for (const child of children) this.targets.delete(this.eventId(child));
      this.byTarget.delete(eventId);
    }
  }
}

class RoomEdits extends RoomRelations<MessageEditPayload> {
  constructor() { super(edit => edit.editEventId); }

  latest(message: Message) {
    const versions = this.byTarget.get(message.eventId);
    if (!versions) return undefined;
    let latest: MessageEditPayload | undefined;
    for (const edit of versions) {
      if (edit.sender !== message.sender) continue;
      if (!latest || newer(edit, latest.editTimestamp, latest.editEventId)) latest = edit;
    }
    return latest;
  }
}

type Reaction = Pick<MessageReactionPayload, "reactionEventId" | "key" | "sender" | "isOwn">;

function summarizeReactions(events: Reaction[]): MessageReaction[] {
  const groups = new Map<string, { key: string; senders: Set<string>; reactedByMe: boolean }>();
  for (const { key, sender, isOwn } of events) {
    // Match the variation selectors accepted by remove_room_reaction.
    const normalized = key.replace(/[\uFE0E\uFE0F]/g, "");
    let group = groups.get(normalized);
    if (!group) {
      group = { key, senders: new Set(), reactedByMe: false };
      groups.set(normalized, group);
    }
    group.senders.add(sender);
    group.reactedByMe ||= isOwn;
  }
  return [...groups.values()].map(({ key, senders, reactedByMe }) => ({
    key, count: senders.size, reactedBy: [...senders].sort(), reactedByMe,
  })).sort((a, b) => a.key < b.key ? -1 : a.key > b.key ? 1 : 0);
}

// Only derived summaries are disposable. Matrix can deliver a reaction on a
// different page from its target. Keep the minimum fields for replay and undo.
type Summaries = Map<Reaction[], MessageReaction[]>;

class RoomReactions extends RoomRelations<Reaction> {
  private readonly summaries: Summaries;

  constructor(summaries: Summaries) {
    super(event => event.reactionEventId);
    this.summaries = summaries;
  }

  add({ targetEventId, reactionEventId, key, sender, isOwn }: MessageReactionPayload) {
    const events = this.byTarget.get(targetEventId);
    if (!this.remember(targetEventId, { reactionEventId, key, sender, isOwn })) return false;
    if (events) this.summaries.delete(events);
    return true;
  }

  redact(eventId: string) {
    const children = this.byTarget.get(eventId);
    if (children) this.summaries.delete(children);
    const target = this.targets.get(eventId);
    const events = target && this.byTarget.get(target);
    if (events) this.summaries.delete(events);
    this.remove(eventId);
    // Clear stale chips on already-projected copies after the last redaction.
    if (target && !this.byTarget.has(target)) this.byTarget.set(target, []);
  }

  project(message: Message) {
    if (message.membershipNotice || message.directCallNotice || message.decryptionFailed) return message;
    const events = this.byTarget.get(message.eventId);
    if (!events) return message;
    let reactions = this.summaries.get(events);
    if (reactions) {
      this.summaries.delete(events);
      this.summaries.set(events, reactions);
    } else if (events.length) {
      reactions = summarizeReactions(events);
      this.summaries.set(events, reactions);
      if (this.summaries.size > MAX_SUMMARIES) this.summaries.delete(this.summaries.keys().next().value!);
    }
    return reactions === message.reactions ? message : { ...message, reactions };
  }
}

const MAX_ROOMS = 10;
const MAX_SUMMARIES = 512;
const REUSE_TAIL_MS = 15_000;
const SYNC_FRESH_MS = 45_000;
const MAX_CONFIRMED_AGE_MS = 120_000;

interface TailRequest {
  requestedAt: number;
  latestEventId?: string;
}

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
      reactions: message.reactions?.map((reaction) => ({
        ...reaction, ...(reaction.reactedBy && { reactedBy: [...reaction.reactedBy] }),
      })),
    })),
  };
}

type RedactionListener = (roomId: string, eventId: string) => void;

export class MessageCache {
  private snapshots = new Map<string, RoomSnapshot>();
  private pendingPages = new Map<string, Map<string, Promise<MessageBatch>>>();
  private tails = new Map<string, TailRequest>();
  private lastSyncAt = 0;
  private afterSync = new Set<() => void>();

  onNextSync(listener: () => void) {
    this.afterSync.add(listener);
    return () => { this.afterSync.delete(listener); };
  }

  synced(changedRooms: string[], now = Date.now()) {
    for (const room of changedRooms) this.forgetPendingPages(room);
    this.lastSyncAt = now;
    if (this.afterSync.size) {
      const pending = this.afterSync;
      this.afterSync = new Set();
      for (const listener of pending) listener();
    }
  }

  // Never let stale local edits or reactions pollute the authoritative
  // session indexes. Live redactions still take precedence over the preview.
  localPreview(roomId: string, batch: MessageBatch) {
    if (!batch.reactionEvents?.length && !batch.edits?.length && !batch.redactedEventIds?.length) {
      return this.project(roomId, batch.messages);
    }
    const preview = new MessageCache();
    const redactions = this.redacted.get(roomId);
    if (redactions) preview.redacted.set(roomId, new Set(redactions));
    return this.project(roomId, preview.ingest(roomId, batch).messages);
  }

  // A sync arriving during a fetch invalidates its ticket too. A late
  // response may still paint the room, but cannot skip the next refresh.
  beginTail(roomId: string, requestedAt: number): TailRequest {
    const request = { requestedAt };
    this.tails.delete(roomId);
    this.tails.set(roomId, request);
    if (this.tails.size > MAX_ROOMS) this.tails.delete(this.tails.keys().next().value!);
    return request;
  }

  recentTail(roomId: string, now = Date.now()) {
    const request = this.tails.get(roomId);
    if (!request?.latestEventId || !this.snapshots.has(roomId)) return;
    const age = now - request.requestedAt;
    // Only a successful sync after the read can extend reuse. A gap,
    // live change or key update removes the ticket entirely.
    const confirmed = this.lastSyncAt > request.requestedAt &&
      now >= this.lastSyncAt && now - this.lastSyncAt < SYNC_FRESH_MS;
    if (age < 0 || age >= (confirmed ? MAX_CONFIRMED_AGE_MS : REUSE_TAIL_MS)) return;
    return { requestedAt: request.requestedAt, latestEventId: request.latestEventId };
  }

  invalidateTails() {
    this.lastSyncAt = 0;
    this.tails.clear();
    this.pendingPages.clear();
  }

  // Share only overlapping reads. No completed page outlives the request here.
  readPage(roomId: string, from: string | null, limit: number, load: () => Promise<MessageBatch>) {
    let pages = this.pendingPages.get(roomId);
    if (!pages) this.pendingPages.set(roomId, pages = new Map());
    const key = JSON.stringify([from, limit]);
    const pending = pages.get(key);
    if (pending) return pending;
    const request = load().finally(() => {
      pages.delete(key);
      if (!pages.size && this.pendingPages.get(roomId) === pages) this.pendingPages.delete(roomId);
    });
    pages.set(key, request);
    return request;
  }

  forgetPendingPages(roomId: string) {
    this.pendingPages.delete(roomId);
    this.tails.delete(roomId);
  }
  // Revisions and tombstones outlive individual snapshots. An edit can arrive
  // before its target or on a different history page.
  private edits = new Map<string, RoomEdits>();
  private reactions = new Map<string, RoomReactions>();
  private summaries: Summaries = new Map();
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
    return room.remember(targetEventId, edit);
  }

  edit(payload: MessageEditPayload) {
    this.forgetPendingPages(payload.roomId);
    if (this.remember(payload)) this.changed(payload.roomId);
  }

  private rememberReaction(event: MessageReactionPayload) {
    const { roomId, targetEventId, reactionEventId } = event;
    if (this.isRedacted(roomId, targetEventId) || this.isRedacted(roomId, reactionEventId)) return false;
    let room = this.reactions.get(roomId);
    if (!room) {
      room = new RoomReactions(this.summaries);
      this.reactions.set(roomId, room);
    }
    return room.add(event);
  }

  react(event: MessageReactionPayload) {
    this.forgetPendingPages(event.roomId);
    if (this.rememberReaction(event)) this.changed(event.roomId);
  }

  ingest(roomId: string, batch: MessageBatch) {
    for (const id of batch.redactedEventIds ?? []) this.redact(roomId, id);
    let changed = false;
    for (const reaction of batch.reactionEvents ?? []) {
      if (reaction.roomId === roomId && this.rememberReaction(reaction)) changed = true;
    }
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
    const reactions = this.reactions.get(roomId);
    for (let i = 0; i < visible.length; i++) {
      const edited = this.resolve(roomId, visible[i]);
      const resolved = reactions ? reactions.project(edited) : edited;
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
    this.forgetPendingPages(roomId);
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
    this.forgetPendingPages(roomId);

    this.edits.get(roomId)?.remove(eventId);
    this.reactions.get(roomId)?.redact(eventId);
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

  put(roomId: string, snapshot: RoomSnapshot, request?: TailRequest, latestEventId?: string | null) {
    if (request && this.tails.get(roomId) === request && latestEventId && snapshot.isAtLatest &&
        snapshot.messages.length && !snapshot.messages.some(m => m.decryptionFailed || m.eventId.startsWith("local:"))) {
      request.latestEventId = latestEventId;
    } else {
      this.tails.delete(roomId);
    }
    this.snapshots.delete(roomId);
    this.snapshots.set(roomId, cloneSnapshot({
      ...snapshot,
      messages: this.project(roomId, snapshot.messages),
    }));
    if (this.snapshots.size > MAX_ROOMS) {
      const oldest = this.snapshots.keys().next().value;
      if (oldest !== undefined) {
        this.snapshots.delete(oldest);
        this.tails.delete(oldest);
      }
    }
  }

  invalidateSnapshots(rooms?: string[] | null) {
    if (rooms) {
      for (const roomId of rooms) {
        this.snapshots.delete(roomId);
        this.forgetPendingPages(roomId);
      }
    } else {
      this.snapshots.clear();
      this.invalidateTails();
    }
  }
}

export let sessionCache = new MessageCache();

export function clearMessageCache() {
  // Pending requests from the old account can only write to its old cache.
  sessionCache = new MessageCache();
}
