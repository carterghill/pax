import test from "node:test";
import assert from "node:assert/strict";
import { emptySearchFilters, matchesRoomSearch, resultSnippet } from "./roomSearch.ts";

const me = "@alex:home.test";
const message = { eventId: "$one", sender: "@alex:other.test", senderName: "Alex",
  timestamp: new Date("2026-12-10T12:00:00").getTime(), body: "Ask Alex about the Budget" };
const matches = (filters, patch = {}, term = "") =>
  matchesRoomSearch({ ...message, ...patch }, { ...emptySearchFilters, ...filters }, me, term);

test("text, exact sender and structured personal mentions can be combined", () => {
  assert.equal(matches({ sender: me }), false);
  assert.equal(matches({ mentionsMe: true }, { mentionsRoom: true }), false);
  assert.equal(matches({ mentionsMe: true }, { mentionedUserIds: [message.sender] }), false);
  assert.equal(matches({ sender: message.sender, mentionsMe: true }, { mentionedUserIds: [me] }, "budget"), true);
});

test("date bounds use local calendar days with an inclusive start and exclusive end", () => {
  assert.equal(matches({ after: "2026-12-10", before: "2026-12-11" }), true);
  assert.equal(matches({ before: "2026-12-10" }), false);
  assert.equal(matches({ after: "2026-12-11" }), false);
});

test("attachment filters use message metadata and links include ordinary pasted URLs", () => {
  assert.equal(matches({ has: "link" }, { body: "Look at https://example.org" }), true);
  assert.equal(matches({ has: "link" }, { formattedBody: '<a href="https://example.org">agenda</a>' }), true);
  assert.equal(matches({ has: "link" }, { fileMediaRequest: { url: "mxc://example.org/file" } }), false);
  assert.equal(matches({ has: "image" }, { imageMediaRequest: {} }), true);
  assert.equal(matches({ has: "file" }, { fileMediaRequest: {}, fileDisplayName: "Agenda.pdf" }, "pdf"), true);
});

test("local echoes, unreadable ciphertext, and timeline notices are excluded", () => {
  for (const patch of [{ eventId: "local:one" }, { decryptionFailed: true }, { membershipNotice: {} }, { directCallNotice: {} }]) {
    assert.equal(matches({}, patch), false);
  }
});

test("a long result shows the part that matched", () => {
  const snippet = resultSnippet({ ...message, body: "prefix ".repeat(60) + "Budget approved" }, "budget");
  assert.ok(snippet.startsWith("…"));
  assert.ok(snippet.includes("Budget approved"));
});
