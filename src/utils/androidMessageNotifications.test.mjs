import assert from "node:assert/strict";
import test from "node:test";
import {
  canReadVisibleRoom,
  dismissAndroidRoomNotifications,
  listenForAndroidNotificationOpen,
} from "./androidMessageNotifications.ts";
import {
  listenAndroidPushStatus,
  parseAndroidPushStatus,
  shouldDeliverLocalAndroidFallback,
} from "./androidPushStatus.ts";

test("a cold-start tap waits for its room and a warm tap opens exactly once", (t) => {
  const window = new EventTarget();
  t.after(() => { delete globalThis.window; });
  globalThis.window = window;
  const first = { roomId: "!a:server", eventId: "$first" };
  const second = { roomId: "!b:server", eventId: "$second" };
  let pending = JSON.stringify(first);
  window.PaxAndroid = {
    getPendingNotificationOpen: () => pending,
    acknowledgeNotificationOpen: (payload) => { if (payload === pending) pending = null; },
  };
  let stop = listenForAndroidNotificationOpen(() => false);
  assert.equal(pending, JSON.stringify(first));
  stop();
  const opened = [];
  stop = listenForAndroidNotificationOpen((target) => { opened.push(target); return true; });
  assert.equal(pending, null);
  pending = JSON.stringify(second);
  window.dispatchEvent(new Event("pax-android-notification-open"));
  window.dispatchEvent(new Event("pax-android-notification-open"));
  assert.deepEqual(opened, [first, second]);
  stop();
});

test("receipts follow activity focus on Android and window focus on desktop", (t) => {
  t.after(() => { delete globalThis.window; delete globalThis.document; });
  globalThis.document = { visibilityState: "visible", hasFocus: () => false };
  globalThis.window = { PaxAndroid: { isWindowFocused: () => true } };
  assert.equal(canReadVisibleRoom(), true);
  document.visibilityState = "hidden";
  assert.equal(canReadVisibleRoom(), false);
  document.visibilityState = "visible";
  window.PaxAndroid.isWindowFocused = () => false;
  assert.equal(canReadVisibleRoom(), false);
  delete window.PaxAndroid;
  assert.equal(canReadVisibleRoom(), false);
  document.hasFocus = () => true;
  assert.equal(canReadVisibleRoom(), true);
});

test("Android local fallback activates whenever remote push is unconfirmed and disables once registered", (t) => {
  const window = new EventTarget();
  t.after(() => { delete globalThis.window; });
  globalThis.window = window;

  let rawStatus = JSON.stringify({
    state: "retrying",
    remoteAvailable: false,
    retrying: true,
    confirmedAtMs: null,
    retryAfterMs: 5000,
    error: "Gateway down",
  });
  window.PaxAndroid = {
    getPushRegistrationStatus: () => rawStatus,
  };

  const seen = [];
  const stop = listenAndroidPushStatus((status) => seen.push(status));
  assert.equal(seen.length, 1);
  assert.equal(seen[0].state, "retrying");
  assert.equal(shouldDeliverLocalAndroidFallback("mobilePush", seen[0]), true);

  rawStatus = JSON.stringify({
    state: "registered",
    remoteAvailable: true,
    retrying: false,
    confirmedAtMs: 12345,
    retryAfterMs: null,
    error: null,
  });
  window.dispatchEvent(new Event("pax-android-push-status-changed"));
  assert.equal(seen.length, 2);
  assert.equal(seen[1].state, "registered");
  assert.equal(shouldDeliverLocalAndroidFallback("mobilePush", seen[1]), false);

  // Non-Android mobilePush (e.g. iOS) has null status and does not use Android local fallback.
  assert.equal(shouldDeliverLocalAndroidFallback("mobilePush", null), false);
  // mobileLocal always delivers locally.
  assert.equal(shouldDeliverLocalAndroidFallback("mobileLocal", null), true);
  // Corrupt JSON defaults safely to pending (remote unavailable -> local fallback enabled).
  const fallback = parseAndroidPushStatus("{bad");
  assert.equal(fallback.state, "pending");
  assert.equal(fallback.remoteAvailable, false);
  assert.equal(shouldDeliverLocalAndroidFallback("mobilePush", fallback), true);

  stop();
});

test("cross-device room dismissal forwards cleared room IDs and timestamp to Android", (t) => {
  const calls = [];
  t.after(() => { delete globalThis.window; });
  globalThis.window = {
    PaxAndroid: {
      dismissRoomsNotifications: (roomsJson, beforeTimestampMs) => {
        calls.push({ rooms: JSON.parse(roomsJson), beforeTimestampMs });
      },
    },
  };

  dismissAndroidRoomNotifications([], 1000);
  assert.equal(calls.length, 0);

  dismissAndroidRoomNotifications(["!dm:example.org", "!group:example.org"], 4200);
  assert.deepEqual(calls, [{ rooms: ["!dm:example.org", "!group:example.org"], beforeTimestampMs: 4200 }]);
});
