import assert from "node:assert/strict";
import test from "node:test";
import { observeMediaRow } from "./useMediaLifecycle.ts";

function timeline(t) {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const doc = new EventTarget();
  const media = { paused: true, ended: false };
  const row = Object.assign(new EventTarget(), {
    ownerDocument: doc,
    querySelector: () => media,
    contains: node => node === media,
    closest: () => null,
  });
  let notify;
  globalThis.IntersectionObserver = class {
    constructor(callback) { notify = callback; }
    observe(target) { assert.equal(target, row); }
    disconnect() { notify = null; }
  };
  let active = false;
  const dispose = observeMediaRow(row, value => { active = value; });
  t.after(() => {
    dispose();
    delete globalThis.IntersectionObserver;
  });
  return {
    doc, media, row, dispose,
    intersect: isIntersecting => notify([{ isIntersecting }]),
    activeAfter(ms) {
      t.mock.timers.tick(ms);
      return active;
    },
  };
}

test("media waits for visibility and releases only after a sustained exit", t => {
  const { intersect, activeAfter, dispose } = timeline(t);
  assert.equal(activeAfter(500), false);
  intersect(true);
  assert.equal(activeAfter(0), true);
  intersect(false);
  assert.equal(activeAfter(100), true);
  intersect(true);
  assert.equal(activeAfter(500), true);
  intersect(false);
  assert.equal(activeAfter(500), false);
  intersect(true);
  intersect(false);
  dispose();
  assert.equal(activeAfter(500), true);
});

test("playing and buffering survive scrolling until pause or end", t => {
  const { intersect, activeAfter, media, row } = timeline(t);
  for (const event of ["pause", "ended"]) {
    intersect(true);
    intersect(false);
    media.paused = media.ended = false;
    assert.equal(activeAfter(500), true);
    media.paused = event === "pause";
    media.ended = event === "ended";
    row.dispatchEvent(new Event(event));
    assert.equal(activeAfter(500), false);
  }
});

test("paused fullscreen and picture-in-picture players live until exit", t => {
  const { intersect, activeAfter, media, row, doc } = timeline(t);
  intersect(true);
  doc.fullscreenElement = media;
  intersect(false);
  assert.equal(activeAfter(500), true);
  doc.fullscreenElement = null;
  doc.dispatchEvent(new Event("fullscreenchange"));
  assert.equal(activeAfter(500), false);
  intersect(true);
  doc.pictureInPictureElement = media;
  intersect(false);
  assert.equal(activeAfter(500), true);
  doc.pictureInPictureElement = null;
  row.dispatchEvent(new Event("leavepictureinpicture"));
  assert.equal(activeAfter(500), false);
});
