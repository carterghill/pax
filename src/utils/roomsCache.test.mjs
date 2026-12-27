import assert from "node:assert/strict";
import { test } from "node:test";
import { loadPersistedRooms, mergeRoomSnapshot, savePersistedRooms, sidebarAvatarPaths } from "./roomsCache.ts";
import { indexSpaceChildren } from "./spaceTree.ts";

const user = "@alice:example.org";
const projects = { id: "projects", name: "Projects", isSpace: true, membership: "joined", parentSpaceIds: [] };
const order = { order: "b", originServerTs: 12 };
const design = {
  id: "design", name: "Design", isSpace: false, membership: "joined",
  parentSpaceIds: [projects.id], spaceChildOrders: { projects: order },
};
const unlinked = { ...design, parentSpaceIds: [], spaceChildOrders: {} };

function installCache(t) {
  const previous = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  const values = new Map();
  Object.defineProperty(globalThis, "localStorage", { configurable: true, value: {
    getItem: (key) => values.get(key) ?? null,
    setItem: (key, value) => values.set(key, value),
    removeItem: (key) => values.delete(key),
  } });
  t.after(() => {
    if (previous) Object.defineProperty(globalThis, "localStorage", previous);
    else delete globalThis.localStorage;
  });
}

function reopen(rows) {
  savePersistedRooms(user, rows);
  return loadPersistedRooms(user);
}

test("warm restart decodes joined space and DM icons from the account's local paths", (t) => {
  installCache(t);
  const rows = reopen([
    projects,
    { ...projects, id: "invite", membership: "invited" },
    { ...projects, id: "nested", parentSpaceIds: [projects.id] },
    { ...projects, id: "remote" },
    { ...unlinked, isDirect: true, dmPeerUserId: user },
  ]);
  const paths = new Map([
    [projects.id, "C:\\cache\\space.png"], ["invite", "/invite.png"],
    ["nested", "/child.png"], ["remote", "https://example.org/space.png"], [user, "/peer.png"],
  ]);
  assert.deepEqual(sidebarAvatarPaths(rows, (id) => paths.get(id), 900), ["C:\\cache\\space.png", "/peer.png"]);
});

test("warming a full screen of DMs still leaves room for cached spaces", () => {
  const peers = Array.from({ length: 10 }, (_, i) => ({
    ...unlinked, isDirect: true, dmPeerUserId: "@peer" + i, avatarUrl: "/peer" + i,
  }));
  const rows = [...peers, { ...projects, avatarUrl: "/space.png" }];
  assert.deepEqual(sidebarAvatarPaths(rows, () => undefined, 32), [
    "/peer0", "/peer1", "/peer2", "/space.png",
  ]);
});

test("leaving the space keeps its joined channel in Home after reopening", (t) => {
  installCache(t);
  const rows = mergeRoomSnapshot([projects, design], [unlinked], []);
  const restored = reopen(rows);
  assert.deepEqual(restored.map((r) => r.id), [design.id]);
  assert.deepEqual(indexSpaceChildren(restored).roomsBySpace(null).map((r) => r.id), [design.id]);
  assert.deepEqual(restored[0].spaceChildOrders, {});
});

test("a failed parent read preserves placement and order until a successful empty read", (t) => {
  installCache(t);
  const previous = [projects, design];
  const uncertain = mergeRoomSnapshot(previous, [{ ...projects, spaceChildrenIncomplete: true }, unlinked], []);
  assert.deepEqual(uncertain, previous);
  const cached = reopen(uncertain);
  const rows = mergeRoomSnapshot(cached, [projects, unlinked], []);
  const restored = reopen(rows);
  const { roomsBySpace } = indexSpaceChildren(restored);
  assert.deepEqual(restored.map((r) => r.id), [projects.id, design.id]);
  assert.deepEqual(roomsBySpace(projects.id), []);
  assert.deepEqual(roomsBySpace(null).map((r) => r.id), [design.id]);
  assert.deepEqual(roomsBySpace(null)[0].spaceChildOrders, {});
});

test("a shared room keeps only confirmed links and links from incomplete joined spaces", () => {
  const other = { ...projects, id: "other" };
  const newOrder = { order: "a", originServerTs: 21 };
  const previous = { ...design, parentSpaceIds: ["projects", "gone", "other"],
    spaceChildOrders: { projects: order, gone: order, other: order } };
  const partial = { ...other, spaceChildrenIncomplete: true };
  const incoming = { ...design, parentSpaceIds: ["new"], spaceChildOrders: { new: newOrder } };
  const rows = mergeRoomSnapshot([previous], [projects, partial, { ...projects, id: "new" }, incoming], []);
  assert.deepEqual(rows.at(-1).parentSpaceIds, ["new", "other"]);
  assert.deepEqual(rows.at(-1).spaceChildOrders, { new: newOrder, other: order });
  assert.deepEqual(indexSpaceChildren(rows).roomsBySpace(null), []);
});

test("old caches with a departed or invite-only parent still open in Home", (t) => {
  installCache(t);
  for (const spaces of [[], [{ ...projects, membership: "invited" }]]) {
    const restored = reopen([...spaces, design]);
    assert.deepEqual(restored.at(-1).parentSpaceIds, []);
    assert.deepEqual(restored.at(-1).spaceChildOrders, {});
    assert.equal(indexSpaceChildren(restored).roomsBySpace(null)[0].id, design.id);
  }
});

test("a confirmed unlink wins over an optimistic hint while preserving names and invite acknowledgement", () => {
  const seen = { ...design, membership: "invited", inviteSeen: true };
  const incoming = { ...unlinked, membership: "invited", name: "Unnamed" };
  const result = mergeRoomSnapshot([seen], [projects, incoming], [design]).at(-1);
  assert.equal(result.name, "Design");
  assert.equal(result.inviteSeen, true);
  assert.deepEqual(result.parentSpaceIds, []);
});

test("an incomplete first sync keeps a newly created group in Direct Messages", () => {
  const group = { ...unlinked, isDirect: true, roomType: "chat.pax.group_dm", groupAvatarUserIds: ["@a:test", "@b:test"] };
  const snapshot = [{ ...unlinked, roomType: null, name: "Unnamed", isDirect: false }];
  const first = mergeRoomSnapshot([], snapshot, [group]);
  const [next] = mergeRoomSnapshot(first, snapshot, []);
  assert.equal(next.isDirect, true);
  assert.equal(next.dmPeerUserId, null);
  assert.equal(next.name, group.name);
  assert.deepEqual(next.groupAvatarUserIds, group.groupAvatarUserIds);
});

test("cached room metadata cannot authorize previews before current state arrives", (t) => {
  installCache(t);
  const [room, encrypted] = reopen([
    { ...unlinked, joinRule: "invite", isEncrypted: false },
    { ...unlinked, id: "other", isEncrypted: true },
  ]);
  assert.equal(room.joinRule, undefined);
  assert.equal(room.isEncrypted, undefined);
  assert.equal(encrypted.isEncrypted, true);
});
