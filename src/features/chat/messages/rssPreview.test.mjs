import assert from "node:assert/strict";
import test from "node:test";
import { cachedRssArticlePreview, loadRssArticlePreview } from "./rssPreview.ts";
import { subscribePreviewImage } from "./externalPreview.ts";

const feedUrl = "https://example.org/feed";
const article = {
  title: "A headline",
  description: null,
  siteName: null,
  via: null,
  image: null,
  authorImage: null,
  siteImage: null,
  publishedAt: null,
  authors: [],
};
const thumbnail = "https://example.org/thumbnail.png";
const bylinePhoto = "https://example.org/author.png";

function mockPreviews(t, requests = new Map()) {
  globalThis.window = {
    __TAURI_INTERNALS__: {
      invoke: (command, args) => new Promise((resolve) => {
        if (command === "release_matrix_media") {
          requests.set(command, args.leaseId);
          return resolve();
        }
        const url = command === "get_rss_article_preview" ? args.articleUrl : args.url;
        requests.set(url, resolve);
      }),
    },
  };
  t.after(() => { delete globalThis.window; });
  return async (url, result) => {
    assert.ok(requests.has(url), `expected a request for ${url}`);
    requests.get(url)(result);
    await new Promise(setImmediate);
  };
}

test("article details publish without prefetching or retaining image data", async (t) => {
  const requests = new Map();
  const respond = mockPreviews(t, requests);
  const url = "https://example.org/first";
  const previews = [];
  loadRssArticlePreview(url, feedUrl, url, (value) => previews.push(value));

  const illustrated = { ...article, image: thumbnail, authorImage: bylinePhoto };
  await respond(url, illustrated);
  assert.deepEqual(previews, [illustrated]);
  assert.deepEqual([...requests.keys()], [url]);
});

test("hiding a pending preview prevents all follow-up image requests", async (t) => {
  const requests = new Map();
  const respond = mockPreviews(t, requests);
  const url = "https://example.org/hidden";
  const publish = t.mock.fn();
  const cancel = loadRssArticlePreview(url, feedUrl, url, publish);
  cancel();
  await respond(url, { ...article, image: thumbnail, authorImage: bylinePhoto, siteImage: "https://example.org/site.png" });
  assert.deepEqual([...requests.keys()], [url]);
  assert.equal(publish.mock.callCount(), 0);
});

test("a returning article row immediately reuses its metadata and original URLs", async (t) => {
  const respond = mockPreviews(t);
  const url = "https://example.org/returning";
  const image = "https://example.org/returning.png";
  const illustrated = { ...article, image };
  const cancel = loadRssArticlePreview(url, feedUrl, url, () => {});
  await respond(url, illustrated);
  cancel();

  assert.deepEqual(cachedRssArticlePreview(url), illustrated);
  const updates = [];
  loadRssArticlePreview(url, feedUrl, url, (value) => updates.push(value));
  await new Promise(setImmediate);
  assert.deepEqual(updates, [illustrated]);
});

test("an offscreen row releases a late file without publishing it", async (t) => {
  const requests = new Map();
  const respond = mockPreviews(t, requests);
  const publish = t.mock.fn();
  const cancel = subscribePreviewImage(thumbnail, "article", publish);
  await new Promise(setImmediate);
  cancel();
  await respond(thumbnail, "/local/row.png");
  assert.equal(publish.mock.callCount(), 0);
  assert.ok(requests.get("release_matrix_media"));
});

test("previews send display pixels, publish local URLs and release once per row", async (t) => {
  const calls = [];
  globalThis.window = {
    devicePixelRatio: 2,
    __TAURI_INTERNALS__: {
      invoke: async (command, args) => {
        calls.push({ command, args });
        if (command === "get_external_preview_image") return "/local/file.png";
      },
      convertFileSrc: (path) => "asset:" + path,
    },
  };
  t.after(() => { delete globalThis.window; });
  const publish = t.mock.fn();
  const cancel = subscribePreviewImage(bylinePhoto, "icon", publish);
  await new Promise(setImmediate);
  assert.deepEqual(publish.mock.calls[0].arguments, ["asset:/local/file.png"]);
  const leaseId = calls[0].args.leaseId;
  assert.ok(leaseId);
  cancel();
  cancel();
  await new Promise(setImmediate);
  assert.deepEqual(calls, [
    { command: "get_external_preview_image", args: { url: bylinePhoto, kind: "icon", pixels: 128, leaseId } },
    { command: "release_matrix_media", args: { leaseId } },
  ]);
});
