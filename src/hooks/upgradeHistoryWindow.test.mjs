import assert from "node:assert/strict";
import test from "node:test";
import { moveHistoryWindow } from "./upgradeHistoryWindow.ts";

test("predecessor pagination retains four pages and reloads newer cursors in order across rooms", () => {
  const page = i => ({
    source: i < 3 ? "!new" : "!old",
    from: i === 0 || i === 3 ? null : String(i),
    olderToken: i === 2 ? null : String(i + 1),
    messages: [{ eventId: "$" + i }],
  });
  let history = { pages: [], newer: [] };
  for (let i = 0; i < 10; i++) history = moveHistoryWindow(history, page(i), "older");
  assert.deepEqual(history.pages, [9, 8, 7, 6].map(page));
  for (let i = 10; i < 16; i++) {
    history = moveHistoryWindow(history, { ...page(i), messages: [] }, "older");
  }
  assert.equal(history.pages[0].olderToken, "16");
  assert.deepEqual(history.pages.slice(1), [9, 8, 7, 6].map(page));
  for (let i = 5; i >= 0; i--) {
    assert.deepEqual(history.newer.at(-1), { source: page(i).source, from: page(i).from, eventId: undefined });
    history = moveHistoryWindow(history, page(i), "newer");
    assert.deepEqual(history.pages, [i + 3, i + 2, i + 1, i].map(page));
  }
  assert.deepEqual(history.newer, []);
  history = moveHistoryWindow(history, page(4), "older");
  assert.deepEqual(moveHistoryWindow(history, page(12), "around"), { pages: [page(12)], newer: [] });
});
