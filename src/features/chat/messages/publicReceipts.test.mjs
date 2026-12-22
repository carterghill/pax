import assert from "node:assert/strict";
import test from "node:test";
import { PublicReadPositions, receiptEventIds } from "./publicReceipts.ts";
import {
  getSendPublicReceipts, getShowPublicReceipts, setSendPublicReceipts,
  setShowPublicReceipts, subscribeReceiptPrefs,
} from "../../../utils/readReceiptPrefs.ts";

const me = "@me:example.org";
const bob = "@bob:example.org";
const sue = "@sue:example.org";
const hidden = new Set(["@hidden:example.org"]);
const receipt = (eventId, threadId = null, readerId = bob) => ({ readerId, eventId, threadId });
const messages = ["$one", "$two", "$three"];

test("showing receipts is independent of sending, with public sending off by default", t => {
  const data = new Map();
  for (const [key, value] of Object.entries({
    window: new EventTarget(),
    localStorage: { getItem: k => data.get(k) ?? null, setItem: (k, v) => data.set(k, v) },
  })) {
    const previous = Object.getOwnPropertyDescriptor(globalThis, key);
    Object.defineProperty(globalThis, key, { configurable: true, value });
    t.after(() => previous ? Object.defineProperty(globalThis, key, previous) : delete globalThis[key]);
  }
  assert.equal(getSendPublicReceipts(), false);
  assert.equal(getShowPublicReceipts(), true);
  const changes = [];
  const stop = subscribeReceiptPrefs(() => changes.push([getShowPublicReceipts(), getSendPublicReceipts()]));
  setShowPublicReceipts(false);
  setSendPublicReceipts(true);
  setShowPublicReceipts(true);
  stop();
  setSendPublicReceipts(false);
  assert.deepEqual(changes, [[false, false], [false, true], [true, true]]);
});

test("public markers move once per reader and exclude my own account and ignored people", () => {
  const view = new PublicReadPositions();
  view.apply([receipt("$one"), receipt("$two", "main"), receipt("$two", null, sue),
    receipt("$three", null, me), receipt("$three", null, "@hidden:example.org")], null, true);
  assert.deepEqual([...view.byMessage(messages, me, hidden)], [["$two", [bob, sue]]]);
  view.apply([receipt("$three")], null);
  assert.deepEqual(view.byMessage(messages, me, hidden), new Map([["$two", [sue]], ["$three", [bob]]]));
  assert.equal(view.apply([receipt("$three")], null), false);
});

test("a live receipt beats delayed history even when its new target is outside the page", () => {
  const view = new PublicReadPositions();
  view.apply([receipt("$one")], null, true);
  view.apply([receipt("$new")], null);
  view.apply([receipt("$two")], null, true);
  assert.equal(view.byMessage(messages, me, hidden).size, 0);
  assert.deepEqual([...view.byMessage([...messages, "$new"], me, hidden)], [["$new", [bob]]]);
});

test("main and thread markers cannot leak into each other or into upgraded history", () => {
  const rows = [
    { eventId: "$older", historyRoomId: "!old:example.org" },
    { eventId: "local:pending" }, { eventId: "$locked", decryptionFailed: true },
    { eventId: "$call", directCallNotice: {} }, { eventId: "$join", membershipNotice: {} },
    { eventId: "$one" }, { eventId: "$two", threadRootId: "$one" },
  ];
  assert.deepEqual(receiptEventIds(rows, null), ["$one"]);
  assert.deepEqual(receiptEventIds(rows.slice(-1), "$one"), ["$two"]);
  const updates = [receipt("$one", "main"), receipt("$two", "$one"), receipt("$three", "$other")];
  for (const [root, expected] of [[null, "$one"], ["$one", "$two"], ["$other", "$three"]]) {
    const view = new PublicReadPositions();
    view.apply(updates, root);
    assert.deepEqual([...view.byMessage(messages, me, hidden)], [[expected, [bob]]]);
  }
});
