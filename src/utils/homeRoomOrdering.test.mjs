import assert from "node:assert/strict";
import { test } from "node:test";
import { compareHomeRoomOrder, withLiveActivity } from "./homeRoomOrdering.ts";

test("Home keeps the latest activity across overlapping snapshots and favourite changes", () => {
  const rooms = [
    { id: "a", name: "Alpha", membership: "joined", latestEventTs: 5 },
    { id: "b", name: "Beta", membership: "joined", latestEventTs: 10 },
    { id: "c", name: "Gamma", membership: "joined", isFavorite: true },
    { id: "d", name: "Alpha", membership: "invited" },
  ];
  const activity = new Map([["a", 20], ["b", 8], ["d", 30]]);
  const ordered = () => rooms.map((room) => withLiveActivity(room, activity)).sort(compareHomeRoomOrder);
  assert.deepEqual(ordered().map((r) => [r.id, r.latestEventTs]), [
    ["c", undefined], ["a", 20], ["b", 10], ["d", undefined],
  ]);
  rooms[2].isFavorite = false;
  assert.deepEqual(ordered().map((r) => r.id), ["a", "b", "d", "c"]);
});
