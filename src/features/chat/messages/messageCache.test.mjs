import assert from "node:assert/strict";
import test from "node:test";
import { MessageCache } from "./messageCache.ts";

const roomA = "!a:example.org";
const roomB = "!b:example.org";
const deleted = { eventId: "$gone", body: "deleted text", reactions: [] };
const kept = { eventId: "$keep", body: "still here", reactions: [] };
const snapshot = (...messages) => ({ messages, olderToken: "older", isAtLatest: true });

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
