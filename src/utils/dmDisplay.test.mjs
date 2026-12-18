import assert from "node:assert/strict";
import test from "node:test";
import { canOpenDirectRoom, isDmChatUi } from "./dmDisplay.ts";

const peer = "@Bob:example.org";
const pair = {
  id: "!pair:example.org", membership: "joined", isDirect: true,
  dmPeerUserId: peer, directTargetUserId: peer,
};

test("a group remains a chat but a surviving direct target cannot open it as a DM", () => {
  const group = { ...pair, dmPeerUserId: null };
  assert.equal(isDmChatUi(group), true);
  assert.equal(canOpenDirectRoom(group, peer), false);
  assert.equal(canOpenDirectRoom(pair, peer), true);
});

test("opening a DM requires the exact peer and a current joined room", () => {
  assert.equal(canOpenDirectRoom(pair, "@bob:example.org"), false);
  assert.equal(canOpenDirectRoom(null, peer), false);
  for (const changes of [
    { dmPeerUserId: "@eve:example.org" },
    { directTargetUserId: "@eve:example.org" },
    { isDirect: false },
    { membership: "invited" },
    { replacementRoomId: "!group:example.org" },
    { upgradePending: true },
    { isSpace: true },
  ]) {
    assert.equal(canOpenDirectRoom({ ...pair, ...changes }, peer), false, JSON.stringify(changes));
  }
});
