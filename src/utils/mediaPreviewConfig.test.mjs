import assert from "node:assert/strict";
import { test } from "node:test";
import {
  EMPTY_MEDIA_PREVIEW_CONFIG,
  PENDING_MEDIA_PREVIEW_CONFIG,
  applyMediaPreviewUpdate,
  isMediaItemVisible,
  mediaPreviewSelection,
  resolveInviteAvatarPolicy,
  resolveMediaPreviewPolicy,
  shouldAutoFetchExternalPreview,
  shouldShowInviteAvatars,
  shouldShowMediaPreviews,
} from "./mediaPreviewConfig.ts";

test("settings distinguish inheritance from a matching room override and preserve invite preferences", () => {
  const id = "!a:example.org";
  const config = {
    global: { media_previews: "private" },
    rooms: { [id]: { media_previews: "private", invite_avatars: "off" } },
  };
  assert.equal(mediaPreviewSelection(EMPTY_MEDIA_PREVIEW_CONFIG), "on");
  assert.equal(mediaPreviewSelection(config, id), "private");
  assert.equal(mediaPreviewSelection(config, "!missing:example.org"), "inherit");
  const reset = applyMediaPreviewUpdate(config, {
    global: null, rooms: { [id]: { invite_avatars: "off" } },
  }, [id]);
  assert.equal(mediaPreviewSelection(reset, id), "inherit");
  assert.equal(resolveMediaPreviewPolicy(reset, id), "private");
  assert.equal(shouldShowInviteAvatars(reset, id), false);
  assert.equal(mediaPreviewSelection(config, id), "private");
});

test("sync applies only the scopes that changed while waiting for saves to reach the store", () => {
  const id = "!a:example.org";
  const other = "!b:example.org";
  const local = { global: { media_previews: "off" }, rooms: { [id]: { media_previews: "off" } } };
  const remote = { global: { media_previews: "on" }, rooms: { [other]: { media_previews: "private" } } };
  const merged = applyMediaPreviewUpdate(local, remote, [other]);
  assert.equal(mediaPreviewSelection(merged), "off");
  assert.equal(mediaPreviewSelection(merged, id), "off");
  assert.equal(mediaPreviewSelection(merged, other), "private");
  assert.equal(mediaPreviewSelection(applyMediaPreviewUpdate(merged, remote, [null])), "on");
  assert.equal(mediaPreviewSelection(applyMediaPreviewUpdate(merged, remote, [id]), id), "inherit");
  assert.deepEqual(applyMediaPreviewUpdate(local, remote, null), remote);
  assert.deepEqual(applyMediaPreviewUpdate(PENDING_MEDIA_PREVIEW_CONFIG, remote, [other]), remote);
});

test("unreadable or pending settings block automatic previews until absence is confirmed", () => {
  const roomId = "!space:example.org";
  for (const [snapshot, allowed] of [[PENDING_MEDIA_PREVIEW_CONFIG, false], [EMPTY_MEDIA_PREVIEW_CONFIG, true]]) {
    assert.equal(shouldShowInviteAvatars(snapshot, roomId), allowed);
    for (const joinRule of ["invite", "public", undefined]) {
      assert.equal(shouldAutoFetchExternalPreview({ snapshot, roomId, joinRule, isEncryptedRoom: false }), allowed);
    }
  }
});

test("defaults absent fields to on and resolves unknown values to off", () => {
  assert.equal(resolveMediaPreviewPolicy(EMPTY_MEDIA_PREVIEW_CONFIG, "!r:example.org"), "on");
  assert.equal(resolveInviteAvatarPolicy(EMPTY_MEDIA_PREVIEW_CONFIG, "!r:example.org"), "on");
  assert.equal(shouldShowMediaPreviews(EMPTY_MEDIA_PREVIEW_CONFIG, "!r:example.org", "public"), true);
  assert.equal(shouldShowInviteAvatars(EMPTY_MEDIA_PREVIEW_CONFIG, "!r:example.org"), true);

  for (const bad of ["maybe", "always", "", 123, true, null, {}]) {
    const snap = {
      global: { media_previews: bad, invite_avatars: bad },
      rooms: {},
    };
    assert.equal(resolveMediaPreviewPolicy(snap, "!r:example.org"), "off");
    assert.equal(resolveInviteAvatarPolicy(snap, "!r:example.org"), "off");
    assert.equal(shouldShowMediaPreviews(snap, "!r:example.org", "invite"), false);
    assert.equal(shouldShowInviteAvatars(snap, "!r:example.org"), false);
  }
});

test("resolves media_previews and invite_avatars independently with per-field room overrides", () => {
  const snap = {
    global: { media_previews: "off", invite_avatars: "off" },
    rooms: {
      "!a:example.org": { media_previews: "on" },
      "!b:example.org": { invite_avatars: "on" },
      "!c:example.org": { media_previews: "unknown_future_value" },
    },
  };

  // Room !a overrides media_previews only; inherits global invite_avatars = off.
  assert.equal(resolveMediaPreviewPolicy(snap, "!a:example.org"), "on");
  assert.equal(resolveInviteAvatarPolicy(snap, "!a:example.org"), "off");

  // Room !b overrides invite_avatars only; inherits global media_previews = off.
  assert.equal(resolveMediaPreviewPolicy(snap, "!b:example.org"), "off");
  assert.equal(resolveInviteAvatarPolicy(snap, "!b:example.org"), "on");

  // Room !c unknown override resolves to off (does not fall back to global).
  assert.equal(resolveMediaPreviewPolicy(snap, "!c:example.org"), "off");

  // Missing room falls back to global.
  assert.equal(resolveMediaPreviewPolicy(snap, "!missing:example.org"), "off");
  assert.equal(resolveInviteAvatarPolicy(snap, "!missing:example.org"), "off");
});

test("private policy allows only invite, knock, restricted, and knock_restricted join rules", () => {
  const snap = {
    global: { media_previews: "private" },
    rooms: {},
  };

  for (const allowed of ["invite", "knock", "restricted", "knock_restricted"]) {
    assert.equal(shouldShowMediaPreviews(snap, "!r:example.org", allowed), true, allowed);
  }
  for (const blocked of ["public", "private", "custom_rule", "", null, undefined]) {
    assert.equal(shouldShowMediaPreviews(snap, "!r:example.org", blocked), false, String(blocked));
  }
});

test("remembers individual reveal/hide overrides and gates external fetches in encrypted rooms", () => {
  const offSnap = { global: { media_previews: "off" }, rooms: {} };
  assert.equal(isMediaItemVisible({ snapshot: offSnap, roomId: "!r:example.org", joinRule: "invite" }), false);
  assert.equal(isMediaItemVisible({ snapshot: offSnap, roomId: "!r:example.org", joinRule: "invite", override: true }), true);

  const onSnap = { global: { media_previews: "on" }, rooms: {} };
  assert.equal(isMediaItemVisible({ snapshot: onSnap, roomId: "!r:example.org", joinRule: "public" }), true);
  assert.equal(isMediaItemVisible({ snapshot: onSnap, roomId: "!r:example.org", joinRule: "public", override: false }), false);

  // Encrypted rooms block automatic external preview fetches even when media_previews is "on".
  assert.equal(
    shouldAutoFetchExternalPreview({
      snapshot: onSnap,
      roomId: "!enc:example.org",
      joinRule: "invite",
      isEncryptedRoom: true,
    }),
    false,
  );
  // Explicit user action overrides the block.
  assert.equal(
    shouldAutoFetchExternalPreview({
      snapshot: onSnap,
      roomId: "!enc:example.org",
      joinRule: "invite",
      isEncryptedRoom: true,
      override: true,
    }),
    true,
  );
  // Unencrypted rooms follow media_previews policy.
  assert.equal(
    shouldAutoFetchExternalPreview({
      snapshot: onSnap,
      roomId: "!plain:example.org",
      joinRule: "public",
      isEncryptedRoom: false,
    }),
    true,
  );
  assert.equal(
    shouldAutoFetchExternalPreview({
      snapshot: offSnap,
      roomId: "!plain:example.org",
      joinRule: "public",
      isEncryptedRoom: false,
    }),
    false,
  );
});
