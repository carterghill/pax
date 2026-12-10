import assert from "node:assert/strict";
import test from "node:test";
import { canReadVisibleRoom, listenForAndroidNotificationOpen } from "./androidMessageNotifications.ts";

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
