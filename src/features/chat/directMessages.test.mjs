import assert from "node:assert/strict";
import test from "node:test";
import { mockIPC } from "@tauri-apps/api/mocks";
import {
  editMessage, findDirectMessageRoom, sendFileMessage, sendFirstDirectMessage, sendMessage, sendRssThreadReply,
} from "./api.ts";

test("the exact selected recipient reaches lookup, draft and room sends", async (t) => {
  globalThis.window = {};
  t.after(() => { delete globalThis.window; });
  const calls = [];
  mockIPC((command, args) => { calls.push([command, args]); });

  const peerUserId = "@Bob:example.org";
  const roomId = "!old:example.org";
  await findDirectMessageRoom(peerUserId);
  await sendFirstDirectMessage({ peerUserId, body: "hello" });
  const target = { roomId, expectedDmPeerUserId: peerUserId };
  await sendMessage({ ...target, body: "reply", replyToEventId: "$original" });
  await editMessage({ ...target, body: "edit", eventId: "$original" });
  await sendFileMessage({ ...target, contentUri: "mxc://example.org/photo", fileName: "photo.jpg", mimeType: "image/jpeg" });
  await sendRssThreadReply({ ...target, thread: { rootEventId: "$root" }, body: "thread" });

  assert.deepEqual(calls.map(([command]) => command), [
    "find_direct_message_room", "send_first_direct_message", "send_message",
    "edit_message", "send_file_message", "send_rss_thread_reply",
  ]);
  for (const [, args] of calls.slice(0, 2)) assert.equal(args.peerUserId, peerUserId);
  for (const [, args] of calls.slice(2)) {
    assert.equal(args.roomId, roomId);
    assert.equal(args.expectedDmPeerUserId, peerUserId);
  }
});
