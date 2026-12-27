import assert from "node:assert/strict";
import { test } from "node:test";
import { inlineMediaAspectBoxStyle, matrixPreviewEdge } from "./inlineMediaLayout.ts";

test("physical preview pixels cover the reserved CSS box at each display scale", () => {
  const frame = inlineMediaAspectBoxStyle(3200, 2400, 400);
  assert.equal(frame.aspectRatio, "3200 / 2400");
  assert.equal(frame.maxHeight, 400);
  for (const scale of [1, 1.25, 1.5, 2]) {
    const edge = matrixPreviewEdge(3200, 2400, false, scale);
    assert.ok(edge >= frame.width * scale && edge < frame.width * scale + 64);
  }
  assert.equal(matrixPreviewEdge(2400, 3200, false, 2), 832);
  assert.equal(matrixPreviewEdge(3200, 2400, true, 2), 320);
  assert.equal(matrixPreviewEdge(40, 16, false, 1), 64);
  assert.equal(matrixPreviewEdge(100000, 1, false, 2), 4096);
});

test("invalid metadata never produces a broken aspect ratio or a zero pixel request", () => {
  for (const width of [0, -1, NaN, Infinity]) {
    assert.equal(inlineMediaAspectBoxStyle(width, 600, 400), null);
    assert.ok(matrixPreviewEdge(width, 600, false, 1) >= 400);
  }
});
