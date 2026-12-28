import assert from "node:assert/strict";
import test from "node:test";
import { readTextPreview, TEXT_PREVIEW_MAX_BYTES as limit } from "./textPreview.ts";

test("local text preview requests bounded ranges and distinguishes EOF from truncation", async t => {
  const signal = new AbortController().signal;
  for (const size of [0, 43, limit - 1, limit, limit + 1, limit * 100]) {
    let next = 0;
    t.mock.method(globalThis, "fetch", async (_, init) => {
      const [, start, end] = /^bytes=(\d+)-(\d+)$/.exec(init.headers.Range).map(Number);
      assert.equal(init.signal, signal);
      assert.equal(start, next);
      assert.ok(end <= limit && end - start < 512 * 1024);
      if (start >= size) return new Response(null, { status: 416 });
      next = Math.min(size, end + 1);
      return new Response(new Uint8Array(next - start).fill(65), { status: 206 });
    });
    const result = await readTextPreview("asset://localhost/file", true, signal);
    assert.equal(result.truncated, size > limit);
    assert.equal(result.bytes.length, Math.min(limit, size));
    if (size) assert.equal(result.bytes.at(-1), 65);
    t.mock.restoreAll();
  }
});

test("a server that ignores ranges is cancelled after the preview limit", async t => {
  let cancelled = false;
  const body = new ReadableStream({
    pull(controller) { controller.enqueue(new Uint8Array(128 * 1024)); },
    cancel() { cancelled = true; },
  });
  t.mock.method(globalThis, "fetch", async () => new Response(body));
  const result = await readTextPreview("asset://localhost/log", true, new AbortController().signal);
  assert.equal(result.bytes.length, limit);
  assert.equal(result.truncated, true);
  assert.equal(cancelled, true);
});
