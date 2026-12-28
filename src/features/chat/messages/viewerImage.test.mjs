import assert from "node:assert/strict";
import test from "node:test";
import { acquireViewerImage, viewerPixels } from "./viewerImage.ts";

test("viewer pixels cover the CSS frame at display density without following unused desktop width", () => {
  assert.equal(viewerPixels(1000, 850, 1), 1024);
  assert.equal(viewerPixels(3840, 1080, 1), 1024);
  assert.equal(viewerPixels(1920, 1080, 2), 1920);
  assert.equal(viewerPixels(800, 1280, 1.25), 1408);
  assert.equal(viewerPixels(400, 600, 1), 512);
});

test("viewer copies only use the existing attachment or the checked external image command", async t => {
  const calls = [];
  globalThis.window = {
    __TAURI_INTERNALS__: {
      invoke: async (cmd, args) => {
        calls.push([cmd, args]);
        return cmd === "release_matrix_media" ? true : "/cache/preview.png";
      },
    },
  };
  t.after(() => { delete globalThis.window; });
  const url = "https://example.org/photo.jpg";
  for (const path of ["/cache/original.jpg", null]) {
    const lease = acquireViewerImage(url, path, 1024);
    assert.equal(await lease.path, "/cache/preview.png");
    lease.dispose();
    await new Promise(setImmediate);
    const leaseId = calls[0][1].leaseId;
    assert.ok(leaseId);
    assert.deepEqual(calls.shift(), path
      ? ["get_viewer_image_preview", { sourcePath: path, pixels: 1024, leaseId }]
      : ["get_external_preview_image", { url, kind: "viewer", pixels: 1024, leaseId }]);
    assert.deepEqual(calls.shift(), ["release_matrix_media", { leaseId }]);
  }
  assert.equal(calls.length, 0);
});

test("animations, unsupported types and displays beyond the resizer limit use the original", () => {
  assert.equal(acquireViewerImage("asset:local", "/cache/animation.gif", 1024), null);
  assert.equal(acquireViewerImage("https://example.org/a.GIF?q=1", null, 1024), null);
  assert.equal(acquireViewerImage("blob:local", null, 1024), null);
  assert.equal(acquireViewerImage("asset:local", "/cache/photo.jpg", 4224), null);
});
