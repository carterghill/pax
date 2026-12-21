import assert from "node:assert/strict";
import test from "node:test";
import { canStartThread, mergeThreadReplies, partitionRoomTimeline, threadReplyCount } from "./roomThreads.ts";

function message(eventId, fields = {}) {
  return { eventId, body: eventId, timestamp: 1, ...fields };
}

const root = message("$article");
const articles = new Map([[root.eventId, { root, article: { url: "https://example.org/story" } }]]);

test("the room shows the article while native and earlier regular replies share a drawer", () => {
  const legacy = message("$legacy", { replyTo: { eventId: root.eventId } });
  const native = message("$thread", { threadRootId: root.eventId, replyTo: { eventId: legacy.eventId } });
  const followUp = message("$followup", { replyTo: { eventId: legacy.eventId } });
  const ordinary = message("$ordinary");
  const ordinaryReply = message("$normal", { replyTo: { eventId: ordinary.eventId } });
  const otherThread = message("$other-thread", { threadRootId: ordinary.eventId });
  const { visibleMessages, replies, rootByReply } = partitionRoomTimeline(
    [root, legacy, ordinary, native, ordinaryReply, followUp, otherThread],
    articles,
  );
  assert.deepEqual(visibleMessages, [root, ordinary, ordinaryReply]);
  assert.deepEqual(replies.get(ordinary.eventId), [otherThread]);
  assert.deepEqual(replies.get(root.eventId), [legacy, native, followUp]);
  assert.equal(rootByReply.get(native.eventId), root.eventId);
  assert.equal(threadReplyCount(root, replies.get(root.eventId)), 3);
});

test("an RSS reply stays out of the timeline if its root is on a different page", () => {
  const native = message("$thread", { threadRootId: root.eventId });
  const ancestor = message("$old-reply", { replyTo: { eventId: root.eventId } });
  const followUp = message("$followup", { replyTo: { eventId: ancestor.eventId } });
  const result = partitionRoomTimeline([native, followUp], articles, new Map([[ancestor.eventId, ancestor]]));
  assert.deepEqual(result.visibleMessages, []);
  assert.deepEqual(result.replies.get(root.eventId), [native, followUp]);
});

test("a server bundle and sync echo are counted once, while new replies increase the count", () => {
  const article = { ...root, threadSummary: { count: 12, latestEventId: "$last", latestTimestamp: 20 } };
  const bundled = message("$last", { timestamp: 20, threadRootId: root.eventId });
  const sent = message("$sent", { timestamp: 30, threadRootId: root.eventId });
  const synced = { ...sent, timestamp: 32, body: "new reply" };
  const legacy = message("$legacy", { timestamp: 5, replyTo: { eventId: root.eventId } });
  const replies = mergeThreadReplies([bundled, sent, legacy], [synced]);
  assert.deepEqual(replies, [legacy, bundled, synced]);
  assert.equal(threadReplyCount(article, replies), 14);
});

test("an attachment's upload stays in the thread and counts once the send is accepted", () => {
  const pending = message("local:upload", {
    threadRootId: root.eventId,
    localFileUpload: { phase: "uploading", progress: 0.5 },
  });
  const result = partitionRoomTimeline([root, pending], articles);
  assert.deepEqual(result.visibleMessages, [root]);
  assert.deepEqual(result.replies.get(root.eventId), [pending]);
  assert.equal(threadReplyCount(root, [pending]), 0);
  assert.equal(threadReplyCount(root, [{ ...pending, eventId: "$attachment" }]), 1);
});

test("a native room thread groups by root, while regular replies remain inline", () => {
  const original = message("$chat");
  const inline = message("$inline", { replyTo: { eventId: original.eventId } });
  const first = message("$first", { threadRootId: original.eventId, replyTo: { eventId: original.eventId } });
  const next = message("$next", { threadRootId: original.eventId, replyTo: { eventId: first.eventId } });
  const other = message("$other", { threadRootId: inline.eventId });
  const result = partitionRoomTimeline([original, inline, first, next, other], new Map());
  assert.deepEqual(result.visibleMessages, [original, inline]);
  assert.deepEqual(result.replies.get(original.eventId), [first, next]);
  assert.deepEqual(result.replies.get(inline.eventId), [other]);
  assert.equal(result.rootByReply.get(next.eventId), original.eventId);
  assert.equal(result.threads.get(original.eventId).article, undefined);
});

test("off-page room roots support notification jumps and missing roots leave messages visible", () => {
  const original = message("$offpage");
  const reply = message("$child", { threadRootId: original.eventId });
  const missing = partitionRoomTimeline([reply], new Map());
  assert.deepEqual(missing.visibleMessages, [reply]);
  const result = partitionRoomTimeline([reply], new Map(), new Map([[original.eventId, original]]));
  assert.equal(result.threads.get(result.rootByReply.get(reply.eventId)).root, original);
  assert.deepEqual(result.visibleMessages, []);
});

test("a server bundle alone exposes a room thread", () => {
  const original = message("$chat", { threadSummary: { count: 7 } });
  const result = partitionRoomTimeline([original], new Map());
  assert.equal(result.threads.get(original.eventId).root, original);
  assert.equal(threadReplyCount(original, []), 7);
});

test("only sent, readable room messages can start a thread with send permission", () => {
  assert.equal(canStartThread(message("$ok"), true), true);
  assert.equal(canStartThread(message("$ok"), false), false);
  assert.equal(canStartThread(message("local:upload"), true), false);
  for (const fields of [{ historyRoomId: "!old" }, { threadRootId: "$existing" }, { decryptionFailed: true },
    { membershipNotice: {} }, { directCallNotice: {} }]) {
    assert.equal(canStartThread(message("$no", fields), true), false);
  }
});
