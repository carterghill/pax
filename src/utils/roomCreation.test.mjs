import assert from "node:assert/strict";
import { afterEach, beforeEach, test } from "node:test";
import { mockIPC } from "@tauri-apps/api/mocks";
import { submitRoomCreation } from "./roomCreation.ts";

const parent = "!parent:example.org";
const child = "!created:example.org";

beforeEach(() => { globalThis.window = {}; });
afterEach(() => { delete globalThis.window; });

for (const parentSpaceId of [null, parent]) {
  for (const isEncrypted of [true, false]) {
    test(`${parentSpaceId ? "space" : "standalone"} creation keeps encryption ${isEncrypted ? "on" : "off"} through linking`, async () => {
      const draft = { name: "Design", isSpace: false, membership: "joined", roomType: null, isEncrypted };
      const options = parentSpaceId ? { spaceRoomAccess: "space_members" } : { roomAccess: "invite" };
      const calls = [];
      mockIPC((command, args) => {
        calls.push(command);
        if (command === "retry_created_space_child_link") {
          assert.deepEqual(args, { parentSpaceId, childRoomId: child });
          return;
        }
        assert.equal(args.encrypted, isEncrypted);
        assert.equal(command, parentSpaceId ? "create_room_in_space" : "create_standalone_room");
        return parentSpaceId ? { roomId: child, linkError: "Timed out" } : child;
      });
      const created = await submitRoomCreation(null, parentSpaceId, draft, options);
      assert.equal(created.room.isEncrypted, isEncrypted);
      const finished = await submitRoomCreation(created, parentSpaceId, { ...draft, isEncrypted: !isEncrypted }, {});
      assert.equal(finished.room.isEncrypted, isEncrypted);
      assert.equal(calls.length, parentSpaceId ? 2 : 1);
    });
  }
}

for (const [kind, nested, standalone] of [
  ["room", "create_room_in_space", "create_standalone_room"],
  ["space", "create_sub_space", "create_space"],
]) {
  const isSpace = kind === "space";
  const draft = { name: "Design", membership: "joined", isSpace, avatarUrl: null, roomType: isSpace ? "m.space" : null };

  test(`a ${kind} keeps its original ID and parent across failed link retries`, async () => {
    const calls = [];
    mockIPC((command, args) => {
      calls.push(command);
      if (command === nested) {
        assert.equal(isSpace ? args.parentSpaceId : args.spaceId, parent);
        return { roomId: child, linkError: "Timed out" };
      }
      assert.equal(command, "retry_created_space_child_link");
      assert.deepEqual(args, { parentSpaceId: parent, childRoomId: child });
      if (calls.length === 2) throw new Error("Forbidden");
    });

    const created = await submitRoomCreation(null, parent, draft, {});
    assert.equal(created.room.id, child);
    assert.deepEqual(created.room.parentSpaceIds, []);
    assert.equal(created.pendingLink.error, "Timed out");
    const denied = await submitRoomCreation(created, "!other:example.org", draft, {});
    assert.match(denied.pendingLink.error, /Forbidden/);
    const linked = await submitRoomCreation(denied, parent, draft, {});
    assert.equal(linked.pendingLink, null);
    assert.deepEqual(linked.room.parentSpaceIds, [parent]);
    // A local callback may fail after linking. Finishing again needs no IPC.
    assert.equal(await submitRoomCreation(linked, parent, draft, {}), linked);
    assert.deepEqual(calls, [nested, "retry_created_space_child_link", "retry_created_space_child_link"]);
  });

  test(`a ${kind} can retry a rejected creation and complete on the first link`, async () => {
    let calls = 0;
    mockIPC((command) => {
      assert.equal(command, nested);
      if (++calls === 1) throw new Error("Alias already in use");
      return { roomId: child, linkError: null };
    });
    await assert.rejects(submitRoomCreation(null, parent, draft, {}), /Alias already in use/);
    const linked = await submitRoomCreation(null, parent, draft, {});
    assert.equal(linked.pendingLink, null);
    assert.deepEqual(linked.room.parentSpaceIds, [parent]);
  });

  test(`a standalone ${kind} needs only its original creation request`, async () => {
    mockIPC((command, args) => {
      assert.equal(command, standalone);
      if (isSpace) assert.ok(!("encrypted" in args));
      else assert.equal(args.encrypted, false);
      return child;
    });
    const result = await submitRoomCreation(null, null, draft, {});
    assert.equal(result.pendingLink, null);
    assert.deepEqual(result.room, { ...draft, id: child, parentSpaceIds: [] });
  });
}
