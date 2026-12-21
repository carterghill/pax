import { test } from "node:test";
import assert from "node:assert/strict";
import { ThreadReads, receiptTargets, lastReply, threadActivity } from "./threadReads.ts";

const room = "!feed:test";
const a = "$articleA", b = "$articleB";
const reply = (rootId, timestamp) => ({ rootId, eventId: "$" + timestamp, timestamp, sender: "@other:test", threadRootId: rootId });

test("reading the main timeline targets the last visible event even when the head is hidden", () => {
  const chat = [{ eventId: "$visible" }];
  assert.equal(receiptTargets(chat, "main", true, "$hidden", "$visible", null).eventId, "$visible");
  assert.equal(receiptTargets([], "main", true, "$hidden", null, null).eventId, null);
  assert.equal(receiptTargets(chat, undefined, true, "$reaction", "$visible", null).eventId, "$reaction");
  assert.equal(receiptTargets(chat, "main", false, "$hidden", "$visible", null).eventId, null);
});

test("opening a notification in a thread only acknowledges through the viewed reply", () => {
  const messages = [reply(a, 1), reply(a, 2)];
  assert.equal(receiptTargets(messages, a, false, null, null, "$1").eventId, "$1");
  assert.equal(receiptTargets(messages, a, false, null, null, null).eventId, null);
  assert.equal(receiptTargets(messages, a, true, null, null, null).eventId, "$2");
  const fallback = { eventId: "$ordinary", timestamp: 3 };
  const mixed = receiptTargets([...messages, fallback], a, true, null, null, null);
  assert.equal(mixed.eventId, "$2");
  assert.deepEqual(mixed.local, fallback);
  assert.equal(receiptTargets([fallback], a, true, null, null, null).eventId, null);
});

test("two collapsed threads stay independent across restarts and room-wide acknowledgement", () => {
  const entries = new Map();
  const storage = { getItem: k => entries.get(k), setItem: (k, v) => entries.set(k, v) };
  const account = () => new ThreadReads("@me:test", storage);
  const inbox = account();
  inbox.observe(room, [reply(a, 1), reply(b, 2), reply(a, 3)]);
  assert.deepEqual([...inbox.snapshot(room)], [a, b]);
  inbox.acknowledge(room, [reply(a, 1)]);
  assert.equal(inbox.snapshot(room).size, 2);
  inbox.acknowledge(room, [reply(a, 3)]);
  const restored = account();
  restored.observe(room, [reply(a, 1), reply(a, 3)]);
  assert.deepEqual([...restored.snapshot(room)], [b]);
  assert.equal(new ThreadReads("@other:test", storage).snapshot(room).size, 0);
  restored.observe(room, [reply(a, 5)]);
  restored.acknowledge(room, [{ rootId: null, eventId: "$all", timestamp: 4 }]);
  assert.deepEqual([...restored.snapshot(room)], [a]);
  restored.acknowledge(room, [{ rootId: null, eventId: "$all2", timestamp: 6 }]);
  assert.equal(account().snapshot(room).size, 0);
});

test("own replies and local echoes do not add unread threads", () => {
  const incoming = reply(a, 1);
  const own = { ...reply(a, 2), sender: "@me:test" };
  const local = { ...reply(a, 3), eventId: "local:3" };
  assert.equal(lastReply([incoming, own, local], "@me:test"), incoming);
  assert.equal(lastReply([own, local], "@me:test"), undefined);
});

test("bundled replies outside the page count unless sent by me or an ignored user", () => {
  const activity = latestSender => threadActivity(new Map([[a, { root: { threadSummary: {
    latestEventId: "$unseen", latestTimestamp: 7, latestSender,
  } } }]]), new Map(), "@me:test", new Set(["@ignored:test"]));
  assert.deepEqual(activity("@peer:test"), [{ rootId: a, eventId: "$unseen", timestamp: 7 }]);
  for (const sender of ["@me:test", "@ignored:test", undefined]) assert.deepEqual(activity(sender), []);
});

test("a pending room-wide clear preserves replies received after the click", () => {
  const inbox = new ThreadReads("@me:test");
  inbox.observe(room, [reply(a, 1), reply(b, 2)]);
  const pending = inbox.unreadPositions(room);
  inbox.observe(room, [reply(a, 3)]);
  inbox.acknowledge(room, pending);
  assert.deepEqual([...inbox.snapshot(room)], [a]);
});
