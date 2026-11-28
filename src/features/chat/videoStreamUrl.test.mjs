import assert from "node:assert/strict";
import { test } from "node:test";
import { plainVideoStreamUrl } from "./videoStreamUrl.ts";

const base = "http://paxmatrixmedia.localhost";
const url = "mxc://example.org/clip";
const file = {
  url, v: "v2", iv: "AAAAAAAAAAAAAAAAAAAAAA",
  key: { kty: "oct", alg: "A256CTR", key_ops: ["encrypt", "decrypt"], ext: true, k: "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE" },
  hashes: { sha256: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA" },
};

test("encrypted videos have no streaming URL, even when a plain URL is also present", () => {
  for (const source of [{ file }, { file, url }]) {
    assert.equal(plainVideoStreamUrl({ source, format: "File" }, base), null);
  }
});

test("a plain video URL carries only its validated MXC identifier", () => {
  const request = { source: { url }, format: "File", unexpected: file };
  const stream = new URL(plainVideoStreamUrl(request, base, "video/webm"));
  assert.equal(stream.pathname, "/download.webm");
  assert.deepEqual([...stream.searchParams], [["mxc", url]]);
  assert.equal(plainVideoStreamUrl({ source: { url: url + "?key=synthetic" } }, base), null);
});
