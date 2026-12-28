import assert from "node:assert/strict";
import test from "node:test";
import { clearMessageCache, MessageCache, sessionCache } from "./messageCache.ts";
import {
  getMessages, getMessagesAroundEvent, getRoomMessage, getThreadReplies, removeRoomReaction, searchRoomMessages, sendRoomReaction,
} from "../api.ts";
import { projectMessages } from "./ignoredUsers.ts";

const roomA = "!a:example.org";
const roomB = "!b:example.org";
const deleted = { eventId: "$gone", body: "deleted text", reactions: [] };
const kept = { eventId: "$keep", body: "still here", reactions: [] };
const snapshot = (...messages) => ({ messages, olderToken: "older", isAtLatest: true });

test("only a clean recent tail can skip a room-switch refresh, with its original cursor and time", () => {
  const cache = new MessageCache();
  const start = 5000;
  const remember = () => cache.put(roomA, snapshot(kept), cache.beginTail(roomA, start), "$head");
  remember();
  cache.forgetPendingPages(roomB);
  assert.deepEqual(cache.recentTail(roomA, start + 500), { requestedAt: start, latestEventId: "$head" });
  assert.equal(cache.get(roomA).olderToken, "older");
  assert.equal(cache.recentTail(roomA, start + 15000), undefined);
  assert.equal(cache.recentTail(roomA, start - 1), undefined);
  cache.forgetPendingPages(roomA);
  assert.equal(cache.recentTail(roomA, start), undefined);
  assert.ok(cache.get(roomA), "dirty snapshots are still available offline");
  remember();
  cache.invalidateTails();
  assert.equal(cache.recentTail(roomA, start), undefined);
  remember();
  cache.redact(roomA, kept.eventId);
  assert.equal(cache.recentTail(roomA, start), undefined);
});

test("late responses, incomplete history and failed decryption always require refresh", () => {
  const cache = new MessageCache();
  const request = cache.beginTail(roomA, 1);
  cache.forgetPendingPages(roomA);
  cache.put(roomA, snapshot(kept), request, "$old");
  assert.equal(cache.recentTail(roomA, 2), undefined);
  for (const messages of [[], [{ ...kept, decryptionFailed: true }], [{ eventId: "local:1" }]]) {
    cache.put(roomA, snapshot(...messages), cache.beginTail(roomA, 1), "$new");
    assert.equal(cache.recentTail(roomA, 2), undefined);
  }
});

test("sync confirms unchanged history but never renews a gap, stalled sync or old receipt", () => {
  const cache = new MessageCache();
  cache.put(roomA, snapshot(kept), cache.beginTail(roomA, 1000), "$head");
  cache.synced([roomB], 21000);
  assert.deepEqual(cache.recentTail(roomA, 22000), { requestedAt: 1000, latestEventId: "$head" });
  assert.equal(cache.recentTail(roomA, 67000), undefined);
  cache.synced([], 110000);
  assert.equal(cache.recentTail(roomA, 121000), undefined);
  cache.put(roomA, snapshot(kept), cache.beginTail(roomA, 130000), "$new");
  cache.synced([roomA], 131000);
  cache.synced([], 132000);
  assert.equal(cache.recentTail(roomA, 133000), undefined);
});

test("offline history retries once after sync invalidation and cancels on a room switch", () => {
  const cache = new MessageCache();
  cache.put(roomA, snapshot(kept), cache.beginTail(roomA, 1), "$head");
  const attempts = [];
  const cancel = cache.onNextSync(() => attempts.push("inactive"));
  cancel();
  cache.onNextSync(() => {
    assert.equal(cache.recentTail(roomA, 2), undefined);
    attempts.push("active");
  });
  cache.synced([roomA], 2);
  cache.synced([], 3);
  assert.deepEqual(attempts, ["active"]);
});

test("history reads coalesce by session, room, cursor and limit, only while pending", async t => {
  clearMessageCache();
  const calls = [];
  globalThis.window = { __TAURI_INTERNALS__: {
    invoke: () => {
      const pending = Promise.withResolvers();
      calls.push(pending);
      return pending.promise;
    },
  } };
  t.after(() => { delete globalThis.window; clearMessageCache(); });
  const page = { roomId: roomA, limit: 50 };
  const first = getMessages(page);
  assert.equal(first, getMessages({ ...page, from: null }));
  const others = [
    getMessages({ ...page, from: "older" }),
    getMessages({ ...page, limit: 100 }),
    getMessages({ ...page, roomId: roomB }),
  ];
  assert.equal(calls.length, 4);
  sessionCache.invalidateSnapshots([roomA]);
  const fresh = getMessages(page);
  calls[0].resolve(snapshot(deleted));
  await first;
  assert.equal(fresh, getMessages(page));
  assert.equal(others[2], getMessages({ ...page, roomId: roomB }));
  clearMessageCache();
  const switched = getMessages(page);
  assert.equal(calls.length, 6);
  for (const call of calls.slice(1)) call.resolve(snapshot(kept));
  await Promise.all([...others, fresh, switched]);
  const failed = getMessages(page);
  calls[6].reject(new Error("network"));
  await assert.rejects(failed, /network/);
  const retry = getMessages(page);
  calls[7].resolve(snapshot(kept));
  assert.deepEqual((await retry).messages, [kept]);
});

test("server notices cannot be rewritten or survive tag removal in stale results", () => {
  const cache = new MessageCache();
  const official = { eventId: "$notice", sender: "@server:example.org", body: "Capacity", notice: "server" };
  cache.put(roomA, snapshot(official, kept));
  cache.edit({ roomId: roomA, sender: official.sender, targetEventId: official.eventId,
    editEventId: "$replaced", editTimestamp: 20, body: "Other text" });
  assert.deepEqual(cache.project(roomA, [official]), [official]);
  cache.serverNoticeTag(roomA, false);
  assert.deepEqual(cache.get(roomA), snapshot(kept));
  assert.deepEqual(cache.ingest(roomA, snapshot(official, kept)).messages, [kept]);
  assert.deepEqual(cache.project(roomB, [official]), [official]);
  cache.serverNoticeTag(roomA, true);
  assert.deepEqual(cache.project(roomA, [official]), [official]);
});

test("reopening an inactive room offline returns a clean snapshot with its pagination intact", () => {
  const cache = new MessageCache();
  cache.put(roomA, snapshot(deleted, kept));
  cache.put(roomB, snapshot(deleted));

  cache.redact(roomA, deleted.eventId);

  // This first read is also the fallback when the history request fails.
  assert.deepEqual(cache.get(roomA), snapshot(kept));
  assert.deepEqual(cache.get(roomB), snapshot(deleted));
});

test("deleting the only message clears the cached row before notifying the timeline", () => {
  const cache = new MessageCache();
  cache.put(roomA, snapshot(deleted));
  const received = [];
  const stop = cache.subscribe((roomId, eventId) => {
    assert.deepEqual(cache.get(roomId), snapshot());
    received.push([roomId, eventId]);
  });

  cache.redact(roomA, deleted.eventId);
  cache.redact(roomA, deleted.eventId); // Sync echo of a successful local delete.
  stop();
  cache.redact(roomB, kept.eventId);
  assert.deepEqual(received, [[roomA, deleted.eventId]]);
});

test("stale history and delayed snapshot writes cannot restore a redacted event", () => {
  const cache = new MessageCache();
  cache.put(roomA, snapshot(deleted, kept));
  const stale = cache.get(roomA);
  cache.redact(roomA, deleted.eventId);
  cache.invalidateSnapshots([roomA]);

  assert.deepEqual(cache.withoutRedacted(roomA, stale.messages), [kept]);
  cache.put(roomA, stale);
  assert.deepEqual(cache.get(roomA), snapshot(kept));
});

test("redaction before the first load survives cache resets and stays within the session", () => {
  const cache = new MessageCache();
  cache.redact(roomA, deleted.eventId);
  cache.invalidateSnapshots();
  assert.equal(cache.isRedacted(roomA, deleted.eventId), true);
  assert.equal(cache.isRedacted(roomB, deleted.eventId), false);
  cache.put(roomA, snapshot(deleted));
  assert.deepEqual(cache.get(roomA), snapshot());

  const nextSession = new MessageCache();
  assert.equal(nextSession.isRedacted(roomA, deleted.eventId), false);
  assert.equal(nextSession.get(roomA), undefined);
});

test("reading a snapshot still protects it from eviction and isolates mutable reactions", () => {
  const cache = new MessageCache();
  cache.put(roomA, snapshot({ ...kept, reactions: [{ count: 1 }] }));
  for (let i = 0; i < 9; i++) cache.put(String(i), snapshot(kept));
  cache.get(roomA).messages[0].reactions[0].count++;
  cache.put(roomB, snapshot(kept));
  assert.equal(cache.get("0"), undefined);
  assert.equal(cache.get(roomA).messages[0].reactions[0].count, 1);
});

const alice = "@alice:example.org";
const bob = "@bob:example.org";
const reaction = (reactionEventId, sender = alice, extra = {}) => ({
  roomId: roomA, reactionEventId, targetEventId: kept.eventId, key: "👍", sender, isOwn: sender === alice, ...extra,
});

test("reaction summary eviction preserves duplicates, rollback and redactions across pages", () => {
  const cache = new MessageCache();
  cache.react(reaction("$one"));
  cache.react(reaction("$two", bob));
  const [first] = cache.project(roomA, [kept]);
  for (let i = 0; i < 600; i++) {
    const targetEventId = "$target" + i;
    cache.react(reaction("$event" + i, alice, { targetEventId }));
    cache.project(roomA, [{ eventId: targetEventId }]);
  }
  const [next] = cache.project(roomA, [kept]);
  assert.notEqual(first.reactions, next.reactions);
  assert.deepEqual(first.reactions, next.reactions);
  cache.redact(roomA, "$one");
  assert.deepEqual(cache.project(roomA, [first])[0].reactions[0].reactedBy, [bob]);
  cache.redact(roomA, "$two");
  assert.equal(cache.project(roomA, [first])[0].reactions, undefined);
});

test("live reactions count each sender once and retain the sender until their last copy is redacted", () => {
  const cache = new MessageCache();
  const chips = () => cache.project(roomA, [kept])[0].reactions;
  cache.react(reaction("$first"));
  const revision = cache.revision(roomA);
  cache.react(reaction("$first"));
  assert.equal(cache.revision(roomA), revision);
  cache.react(reaction("$duplicate"));
  assert.deepEqual(chips(), [{ key: "👍", count: 1, reactedBy: [alice], reactedByMe: true }]);
  cache.react(reaction("$bob", bob));
  cache.redact(roomA, "$first");
  cache.redact(roomA, "$first");
  cache.redact(roomA, "$unknown");
  assert.deepEqual(chips(), [{ key: "👍", count: 2, reactedBy: [alice, bob], reactedByMe: true }]);
  cache.redact(roomA, "$duplicate");
  assert.deepEqual(chips(), [{ key: "👍", count: 1, reactedBy: [bob], reactedByMe: false }]);
  cache.react(reaction("$first"));
  cache.redact(roomA, "$bob");
  assert.equal(chips(), undefined);
});

test("history, threads, and snapshots share reaction IDs across pages and out-of-order redactions", () => {
  for (const targetFirst of [true, false]) {
    const cache = new MessageCache();
    const target = () => cache.ingest(roomA, { messages: [kept], prevBatch: null }).messages;
    const early = targetFirst ? target() : null;
    const page = {
      messages: [], prevBatch: "older",
      reactionEvents: [reaction("$one"), reaction("$two"), reaction("$one"), reaction("$gone", bob)],
    };
    cache.redact(roomA, "$gone");
    cache.ingest(roomA, page);
    cache.react(reaction("$one"));
    const rows = cache.project(roomA, early ?? target());
    assert.deepEqual(rows[0].reactions, [{ key: "👍", count: 1, reactedBy: [alice], reactedByMe: true }]);
    cache.put(roomA, snapshot(...rows));
    cache.get(roomA).messages[0].reactions[0].reactedBy.push(bob);
    cache.ingest(roomA, { messages: [], redactedEventIds: ["$one"], prevBatch: null });
    assert.deepEqual(cache.get(roomA).messages[0].reactions[0].reactedBy, [alice]);
    cache.redact(roomA, "$two");
    cache.ingest(roomA, page);
    cache.put(roomA, snapshot(...rows));
    assert.equal(cache.get(roomA).messages[0].reactions, undefined);
    assert.equal(cache.project(roomA, rows)[0].reactions, undefined);
    assert.equal(target()[0].reactions, undefined);
    cache.react(reaction("$new"));
    assert.equal(target()[0].reactions[0].count, 1);
  }
});

test("emoji variants coalesce while senders, keys, targets and rooms stay distinct", () => {
  const cache = new MessageCache();
  const heart = (id, sender, key) => reaction(id, sender, { key });
  cache.ingest(roomA, { messages: [], prevBatch: null, reactionEvents: [
    heart("$a", alice, "❤️"), heart("$b", alice, "❤"), heart("$c", bob, "❤︎"),
    reaction("$other"), reaction("$different", bob, { targetEventId: "$other" }),
    reaction("$foreign", bob, { roomId: roomB }),
  ] });
  const rows = cache.project(roomA, [kept, { ...kept, eventId: "$other" }]);
  const [hearts, thumbs] = rows[0].reactions;
  assert.deepEqual(hearts.reactedBy, [alice, bob]);
  assert.equal(hearts.count, 2);
  assert.deepEqual(thumbs.reactedBy, [alice]);
  assert.deepEqual(rows[1].reactions[0].reactedBy, [bob]);
  assert.deepEqual(cache.project(roomB, [kept]), [kept]);
  assert.equal(projectMessages(rows, new Set([bob]))[0].reactions[0].count, 1);
  assert.equal(hearts.count, 2);
  cache.redact(roomA, kept.eventId);
  assert.deepEqual(cache.project(roomA, [kept]), []);
});

test("local reaction acknowledgements and sync echoes are idempotent in either order", async (t) => {
  t.after(() => { delete globalThis.window; clearMessageCache(); });
  const request = { roomId: roomA, targetEventId: kept.eventId };
  for (const syncFirst of [true, false]) {
    clearMessageCache();
    const sent = reaction("$sent");
    globalThis.window = { __TAURI_INTERNALS__: {
      invoke: async (command) => {
        if (command === "send_room_reaction") return sent;
        assert.equal(command, "remove_room_reaction");
        return ["$sent", "$duplicate"];
      },
    } };
    const chips = () => sessionCache.project(roomA, [kept])[0].reactions;
    const send = sendRoomReaction({ ...request, emoji: sent.key });
    if (syncFirst) sessionCache.react(sent);
    await send;
    if (!syncFirst) sessionCache.react(sent);
    sessionCache.react(reaction("$duplicate"));
    assert.equal(chips()[0].count, 1);
    const remove = removeRoomReaction({ ...request, key: sent.key });
    if (syncFirst) sessionCache.redact(roomA, "$sent");
    await remove;
    assert.equal(chips(), undefined);
    sessionCache.react(reaction("$again"));
    sessionCache.redact(roomA, "$sent");
    sessionCache.react(sent);
    assert.equal(chips()[0].count, 1);
    sessionCache.redact(roomA, "$again");
    assert.equal(chips(), undefined);
  }
});

const original = {
  eventId: "$message", sender: "@alice:example.org", timestamp: 1, body: "photo",
  imageMediaRequest: { source: "mxc://example.org/image" }, imageWidth: 70, imageHeight: 40,
  formattedBody: "<b>photo</b>", mentionedUserIds: ["@bob:example.org"], mentionsRoom: true,
  replyTo: { eventId: "$parent" }, threadRootId: "$root", reactions: [{ key: "A", count: 1 }],
};
const edit = (editEventId, editTimestamp, extra = {}) => ({
  roomId: roomA, targetEventId: original.eventId, sender: original.sender,
  editEventId, editTimestamp, body: editEventId, mentionsRoom: false, ...extra,
});
const history = (eventId, timestamp) => ({
  ...original, edited: true, body: eventId, formattedBody: undefined, mentionsRoom: false,
  mentionedUserIds: undefined, imageMediaRequest: undefined, imageWidth: undefined, imageHeight: undefined,
  edit: { eventId, timestamp, original },
});

test("an SDK preview obeys session redactions without installing provisional relations", () => {
  const cache = new MessageCache();
  cache.redact(roomA, deleted.eventId);
  cache.redact(roomA, "$removed");
  const before = cache.revision(roomA);
  const preview = cache.localPreview(roomA, {
    messages: [deleted, original], edits: [edit("$removed", 6), edit("$local", 4)],
    reactionEvents: [reaction("$temporary", alice, { targetEventId: original.eventId })],
  });
  assert.equal(preview.length, 1);
  assert.equal(preview[0].body, "$local");
  assert.equal(preview[0].reactions[0].key, "👍");
  assert.equal(cache.revision(roomA), before);
  assert.equal(cache.project(roomA, [original])[0], original);
  assert.equal(cache.get(roomA), undefined);
});

test("edits before the target use server time, then event ID, regardless of arrival order", () => {
  for (const reverse of [false, true]) {
    const cache = new MessageCache();
    const edits = [edit("$z", 4), edit("$a", 4), edit("$older", 3), edit("$z", 4)];
    for (const payload of reverse ? edits.reverse() : edits) cache.edit(payload);
    const [latest] = cache.project(roomA, [original]);
    assert.equal(latest.body, "$z");
    assert.equal(latest.edit.timestamp, 4);
    assert.equal(latest.timestamp, original.timestamp);
    assert.equal(latest.eventId, original.eventId);
    assert.equal(latest.imageMediaRequest, undefined);
    assert.equal(latest.mentionedUserIds, undefined);
    assert.equal(latest.mentionsRoom, false);
    assert.equal(latest.formattedBody, undefined);
    assert.equal(latest.reactions, original.reactions);
    assert.equal(latest.threadRootId, original.threadRootId);
    assert.equal(latest.replyTo, original.replyTo);
    assert.equal(cache.project(roomA, [latest])[0], latest);
    cache.redact(roomA, "$older");
    assert.equal(cache.project(roomA, [latest])[0], latest);
    cache.redact(roomA, "$z");
    const [previous] = cache.project(roomA, [latest]);
    assert.equal(previous.body, "$a");
    cache.redact(roomA, "$a");
    const [restored] = cache.project(roomA, [previous]);
    assert.equal(restored.edited, false);
    assert.equal(restored.edit, undefined);
    for (const key of Object.keys(original)) assert.deepEqual(restored[key], original[key], key);
  }
});

test("history, search and cached copies roll back together, including after delayed refreshes", () => {
  const cache = new MessageCache();
  const stale = history("$middle", 4);
  cache.edit(edit("$latest", 5, {
    videoMediaRequest: { source: "video" }, videoThumbnailRequest: { source: "still" }, videoWidth: 200,
  }));
  const batch = cache.ingest(roomA, {
    messages: [stale], prevBatch: "older",
    edits: [edit("$first", 3, { fileMediaRequest: { source: "file" }, fileDisplayName: "report" })],
  });
  assert.equal(batch.messages[0].body, "$latest");
  assert.deepEqual(batch.messages[0].videoThumbnailRequest, { source: "still" });
  cache.put(roomA, snapshot(...batch.messages));
  cache.redact(roomA, "$latest");
  assert.equal(cache.get(roomA).messages[0].body, "$middle");
  assert.equal(cache.get(roomA).messages[0].videoMediaRequest, undefined);
  assert.equal(cache.get(roomA).messages[0].videoThumbnailRequest, undefined);
  cache.ingest(roomA, { messages: [], redactedEventIds: ["$middle"], prevBatch: null });
  cache.edit(edit("$middle", 4));
  cache.put(roomA, snapshot(stale));
  for (const row of [cache.get(roomA).messages[0], cache.project(roomA, batch.messages)[0],
    cache.ingest(roomA, { messages: [stale], prevBatch: null }).messages[0]]) {
    assert.equal(row.body, "$first");
    assert.equal(row.fileDisplayName, "report");
    assert.equal(row.videoWidth, undefined);
  }
  cache.redact(roomA, "$first");
  assert.equal(cache.get(roomA).messages[0].body, "photo");
  assert.equal(cache.get(roomA).messages[0].fileMediaRequest, undefined);
  assert.equal(cache.get(roomA).messages[0].edited, false);
});

test("a redaction before a bundled edit blocks stale history, sync echoes, and snapshot writes", () => {
  const cache = new MessageCache();
  cache.redact(roomA, "$gone");
  cache.edit(edit("$gone", 9));
  const stale = history("$gone", 9);
  const { messages } = cache.ingest(roomA, { messages: [stale], prevBatch: null });
  assert.equal(messages[0].body, "photo");
  cache.invalidateSnapshots();
  cache.put(roomA, snapshot(stale));
  assert.equal(cache.get(roomA).messages[0].edited, false);
  assert.equal(cache.project(roomB, [stale])[0], stale);
  cache.redact(roomA, original.eventId);
  cache.edit(edit("$new", 10));
  assert.deepEqual(cache.project(roomA, [stale]), []);
  assert.deepEqual(cache.get(roomA).messages, []);
});

test("a newer bundled edit survives a stale sync and falls back to the previous page's edit", () => {
  const cache = new MessageCache();
  cache.ingest(roomA, { messages: [], edits: [edit("$first", 3)], prevBatch: "older" });
  cache.ingest(roomA, { messages: [history("$new", 5)], prevBatch: null });
  cache.edit(edit("$old", 2));
  assert.equal(cache.project(roomA, [original])[0].body, "$new");
  cache.redact(roomA, "$new");
  assert.equal(cache.project(roomA, [original])[0].body, "$first");
});

test("replacements are room-, sender- and session-scoped and never modify notices", () => {
  const cache = new MessageCache();
  cache.edit(edit("$spoof", 100, { sender: "@other:example.org" }));
  assert.equal(cache.project(roomA, [original])[0], original);
  cache.edit(edit("$real", 5));
  assert.equal(cache.project(roomA, [original])[0].body, "$real");
  assert.equal(cache.project(roomB, [original])[0], original);
  assert.equal(new MessageCache().project(roomA, [original])[0], original);
  for (const flags of [{ membershipNotice: {} }, { directCallNotice: {} }, { decryptionFailed: true }]) {
    const row = { ...original, ...flags };
    assert.equal(cache.project(roomA, [row])[0], row);
  }
});

test("delayed IPC results share edit state across views and stay in the requesting account", async (t) => {
  const { promise, resolve } = Promise.withResolvers();
  const stale = history("$stale", 2);
  const commands = [];
  globalThis.window = { __TAURI_INTERNALS__: {
    invoke: async (command) => {
      commands.push(command);
      await promise;
      return command === "get_room_message" ? stale : { messages: [stale], prevBatch: null };
    },
  } };
  t.after(() => { delete globalThis.window; clearMessageCache(); });
  const request = { roomId: roomA, eventId: original.eventId };
  const requests = [
    getMessages({ roomId: roomA, limit: 50 }),
    getMessagesAroundEvent(request),
    getRoomMessage(request),
    getThreadReplies({ ...request, includeArticleReplies: false }),
    searchRoomMessages(roomA, "photo", "", null),
  ];
  sessionCache.redact(roomA, "$stale");
  sessionCache.edit(edit("$recent", 3));
  clearMessageCache();
  resolve();
  const results = await Promise.all(requests);
  assert.equal(new Set(commands).size, 5);
  for (const result of results) {
    const row = result.messages ? result.messages[0] : result;
    assert.equal(row.body, "$recent");
  }
  assert.equal(sessionCache.revision(roomA), 0);
  assert.equal(sessionCache.project(roomA, [original])[0], original);
});

test("stickers retain their media across message edits and disappear on redaction", () => {
  const cache = new MessageCache();
  const sticker = { ...original, sticker: true, body: "Waving" };
  cache.put(roomA, snapshot(sticker));
  cache.edit(edit("$edit", 2));
  assert.deepEqual(cache.get(roomA).messages, [sticker]);
  cache.redact(roomA, sticker.eventId);
  assert.deepEqual(cache.get(roomA).messages, []);
});
