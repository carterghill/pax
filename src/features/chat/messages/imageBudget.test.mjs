import assert from "node:assert/strict";
import test from "node:test";
import { decodedBytes, observeImage } from "./imageBudget.ts";

test("preview costs follow aspect ratio and never assume an upscale", () => {
  assert.equal(decodedBytes(3200, 2400, 1088), 1088 * 816 * 4);
  assert.equal(decodedBytes(2400, 3200, 1088), 1088 * 816 * 4);
  assert.equal(decodedBytes(32, 16, 64), 32 * 16 * 4);
  assert.equal(decodedBytes(1600, 1200), 1600 * 1200 * 4);
});

function viewport(t) {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const groups = new Set();
  const subscriptions = new Set();
  globalThis.IntersectionObserver = class {
    nodes = new Set();
    constructor(callback, options) {
      this.callback = callback;
      this.band = options.rootMargin ? "nearby" : "visible";
      groups.add(this);
    }
    observe(node) { this.nodes.add(node); }
    unobserve(node) { this.nodes.delete(node); }
    disconnect() { groups.delete(this); }
  };
  t.after(() => {
    for (const subscription of subscriptions) subscription.dispose();
    delete globalThis.IntersectionObserver;
    assert.equal(groups.size, 0);
  });
  function watch(bytes, root = null, visibleOnly = false) {
    const node = { closest: () => root };
    const changes = [];
    const sub = observeImage(node, bytes, visibleOnly, active => changes.push(active));
    subscriptions.add(sub);
    return {
      changes,
      measure: sub.measure,
      dispose() {
        subscriptions.delete(sub);
        sub.dispose();
      },
      move(band, isIntersecting) {
        for (const group of groups) {
          if (group.band === band && group.nodes.has(node)) group.callback([{ target: node, isIntersecting }]);
        }
      },
    };
  }
  return { watch, groups };
}

test("visible images in separate scroll roots share the budget and always win", async t => {
  const { watch } = viewport(t);
  const thumbnail = watch(decodedBytes(512));
  const photo = watch(decodedBytes(2048), {});
  const other = watch(decodedBytes(1920, 1080));
  thumbnail.move("nearby", true);
  t.mock.timers.tick(150);
  await Promise.resolve();
  assert.deepEqual(thumbnail.changes, [true]);
  photo.move("visible", true);
  other.move("visible", true);
  await Promise.resolve();
  assert.deepEqual(thumbnail.changes, [true, false]);
  assert.deepEqual(photo.changes, [true]);
  assert.deepEqual(other.changes, [true]);
  photo.dispose();
  await Promise.resolve();
  assert.deepEqual(thumbnail.changes, [true, false, true]);
});

test("measured dimensions evict an oversized preload without a reload loop", async t => {
  const { watch } = viewport(t);
  const image = watch(decodedBytes(64));
  image.move("nearby", true);
  t.mock.timers.tick(150);
  await Promise.resolve();
  image.measure(1600, 1200);
  await Promise.resolve();
  assert.deepEqual(image.changes, [true, false]);
  image.move("visible", true);
  await Promise.resolve();
  image.move("visible", false);
  await Promise.resolve();
  t.mock.timers.tick(500);
  await Promise.resolve();
  assert.deepEqual(image.changes, [true, false, true, false]);
});

test("rapid scrolling cancels pending work and original animations only load onscreen", async t => {
  const { watch, groups } = viewport(t);
  const gif = watch(decodedBytes(128), null, true);
  const passing = watch(decodedBytes(128));
  const removed = watch(decodedBytes(128));
  assert.equal(groups.size, 2);
  for (const item of [gif, passing, removed]) item.move("nearby", true);
  await Promise.resolve();
  passing.move("nearby", false);
  removed.dispose();
  t.mock.timers.tick(500);
  await Promise.resolve();
  for (const item of [gif, passing, removed]) assert.deepEqual(item.changes, []);
  gif.move("visible", true);
  await Promise.resolve();
  gif.move("visible", false);
  await Promise.resolve();
  assert.deepEqual(gif.changes, [true, false]);
});

test("nearby files are bounded by both bytes and count", async t => {
  const { watch } = viewport(t);
  const items = [watch(decodedBytes(1024)), ...Array.from({ length: 10 }, () => watch(decodedBytes(64)))];
  for (const item of items) item.move("nearby", true);
  t.mock.timers.tick(150);
  await Promise.resolve();
  const active = () => items.filter(item => item.changes.at(-1)).length;
  assert.equal(active(), 1);
  items[0].move("nearby", false);
  await Promise.resolve();
  assert.equal(active(), 6);
});
