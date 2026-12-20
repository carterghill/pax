import assert from "node:assert/strict";
import { test } from "node:test";
import { compareHomeRoomOrder, homeSections, withLiveActivity } from "./homeRoomOrdering.ts";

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

test("Home separates chats and rooms without duplicating favorites, and searches by peer ID", () => {
  const pair = { id: "!pair", isDirect: true, name: "Jane", dmPeerUserId: "@jsmith:example.org" };
  const group = { id: "!group", isDirect: true, name: "Friends" };
  const favorite = { id: "!favorite", isDirect: true, name: "Family", isFavorite: true };
  const room = { id: "!room", name: "Projects" };
  const rooms = [favorite, group, room, pair];
  assert.deepEqual(homeSections(rooms, ""), {
    favorites: [favorite], messages: [group, pair], standalone: [room],
  });
  assert.deepEqual(homeSections(rooms, " JSmith "), {
    favorites: [], messages: [pair], standalone: [],
  });
  assert.deepEqual(homeSections(rooms, "frien").messages, [group]);
});
