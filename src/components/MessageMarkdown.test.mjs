import assert from "node:assert/strict";
import { after, test } from "node:test";
import { createElement as h } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { mockIPC } from "@tauri-apps/api/mocks";
import { createServer } from "vite";
import { attachmentPreviewItem, previewChoiceKey } from "../utils/mediaPreviewChoices.ts";
import { shouldAutoFetchExternalPreview } from "../utils/mediaPreviewConfig.ts";
import { resolveEmbed } from "../utils/urlEmbed.ts";

// Load the TSX through the app's bundler without opening any network listeners.
const vite = await createServer({
  configFile: false,
  esbuild: { jsx: "automatic" },
  server: { middlewareMode: true, ws: false, watch: null },
  optimizeDeps: { noDiscovery: true },
});
after(() => vite.close());
const { default: MessageMarkdown } = await vite.ssrLoadModule("/src/components/MessageMarkdown.tsx");
const { default: MessageContent } = await vite.ssrLoadModule("/src/features/chat/messages/MessageContent.tsx");
const { RssArticleCard, useRssArticlePreview } = await vite.ssrLoadModule("/src/features/chat/messages/RssArticleCard.tsx");
const { ThemeProvider, useTheme } = await vite.ssrLoadModule("/src/theme/ThemeContext.tsx");
const { MediaPreviewContext, MediaPreviewPreferences, RoomMediaScope, useMediaPreviewConfig } = await vite.ssrLoadModule("/src/context/MediaPreviewContext.tsx");
const { loadPreviewChoices } = await vite.ssrLoadModule("/src/utils/mediaPreviewChoices.ts");

const url = "https://example.org/picture.png";
const roomId = "!room:example.org";
const messageId = "$message";

function render(body, { globalPolicy = "on", policy, isEncrypted, joinRule = "public", revealed = false }) {
  const snapshot = {
    global: { media_previews: globalPolicy },
    rooms: policy ? { [roomId]: { media_previews: policy } } : {},
  };
  const value = {
    isExternalPreviewAllowed: (roomId, joinRule, isEncryptedRoom, key) =>
      shouldAutoFetchExternalPreview({
        snapshot, roomId, joinRule, isEncryptedRoom,
        override: revealed && key === `${messageId}:img:${url}` ? true : undefined,
      }),
  };
  return renderToStaticMarkup(h(ThemeProvider, null,
    h(MediaPreviewContext.Provider, { value },
      h(RoomMediaScope, { roomId, joinRule, isEncrypted },
        h(MessageMarkdown, { messageId, onOpenDirectImage: () => {} }, body)))));
}

for (const body of [url, `[photo](${url})`, `![photo](${url})`]) {
  test(`external image privacy for ${body}`, () => {
    for (const options of [
      { globalPolicy: "off", isEncrypted: false },
      { policy: "off", isEncrypted: false },
      { policy: "private", joinRule: "public", isEncrypted: false },
      { isEncrypted: true },
      { isEncrypted: undefined },
    ]) {
      const html = render(body, options);
      assert.doesNotMatch(html, /<img\b|rel="preload"|data-pax-open-image-viewer/);
      assert.match(html, /Load external image/);
    }
    for (const options of [
      { isEncrypted: false },
      { policy: "private", joinRule: "invite", isEncrypted: false },
      { policy: "off", isEncrypted: true, revealed: true },
    ]) {
      const html = render(body, options);
      assert.ok(html.includes(`src="${url}"`));
      assert.match(html, /data-pax-open-image-viewer/);
    }
  });
}

test("the desktop renderer waits for local previews and still gates private images", async (t) => {
  globalThis.isTauri = true;
  t.after(() => { delete globalThis.isTauri; });
  const allowed = render(url, { isEncrypted: false });
  assert.match(allowed, /data-pax-open-image-viewer/);
  assert.doesNotMatch(allowed, /<img\b|rel="preload"/);
  assert.doesNotMatch(render(url, { isEncrypted: true }), /<img\b|data-pax-open-image-viewer/);

  const { default: ExternalPreviewImage } = await vite.ssrLoadModule("/src/components/ExternalPreviewImage.tsx");
  const frame = renderToStaticMarkup(h(ExternalPreviewImage, {
    src: url, kind: "link", width: 1200, height: 630, style: { display: "block", width: "100%", maxHeight: 250 },
  }));
  assert.match(frame, /aspect-ratio:1200 \/ 630/);
  assert.doesNotMatch(frame, /<img\b|picture\.png/);
});

test("revealing one image leaves other images in the message hidden", () => {
  const other = "https://example.org/other.jpg";
  const html = render(`${url} ${other}`, { isEncrypted: true, revealed: true });
  assert.ok(html.includes(`src="${url}"`));
  assert.ok(!html.includes(`src="${other}"`));
  assert.match(html, /Load external image/);
});

const oldId = "!before:example.org";
const olderId = "!original:example.org";
const user = "@reader:example.org";
const current = { id: roomId, joinRule: "invite", isEncrypted: false };
const old = { id: oldId, joinRule: "public", isEncrypted: false };
const attachment = { source: { url: "mxc://example.org/file" }, format: "File" };

function installStorage(t) {
  const previous = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  const stored = new Map();
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: {
      getItem: (k) => stored.get(k) ?? null,
      setItem: (k, v) => stored.set(k, v),
      removeItem: (k) => stored.delete(k),
    },
  });
  t.after(() => {
    if (previous) Object.defineProperty(globalThis, "localStorage", previous);
    else delete globalThis.localStorage;
  });
  return stored;
}

// Exercise the same component that renders attachments and their Markdown captions.
// Each render starts with an empty session, like reopening the app.
function renderMessage({
  account = user, source = oldId, metadata = [old], policies = {}, global = "on", message = {}, saved = {},
} = {}) {
  const config = {
    global: { media_previews: global },
    rooms: Object.fromEntries(Object.entries(policies).map(([id, media_previews]) => [id, { media_previews }])),
  };
  let choices;
  function Body() {
    const { spacing, palette, typography } = useTheme();
    choices = useMediaPreviewConfig();
    return h(MessageContent, {
      msg: { historyRoomId: source, eventId: messageId, body: url, imageMediaRequest: attachment, ...message },
      selfUserId: account, spacingUnit: spacing.unit, palette, typography,
      onOpenMediaViewer: () => {}, onOpenDirectImage: () => {},
    });
  }
  const html = renderToStaticMarkup(h(ThemeProvider, null,
    h(MediaPreviewPreferences, { userId: account, config, choices: saved },
      h(RoomMediaScope, {
        roomId, joinRule: current.joinRule, isEncrypted: current.isEncrypted,
        getRoom: (id, includeHistory) => includeHistory ? metadata.find(r => r.id === id) : current,
      }, h(Body)))));
  return { html, choices };
}

test("GIFs auto-load in encrypted rooms and honor disabled previews and saved hides", t => {
  installStorage(t);
  const gif = "https://media.giphy.com/media/example/giphy.GIF?size=original";
  const options = { metadata: [{ ...old, isEncrypted: true }], message: { body: gif, imageMediaRequest: undefined } };
  const { html, choices } = renderMessage(options);
  assert.ok(html.includes(`src="${gif}"`));
  assert.match(html, /aria-label="Hide GIF preview"/);
  assert.doesNotMatch(html, />Hide image preview</);
  assert.doesNotMatch(renderMessage({ ...options, global: "off" }).html, /<img\b/);
  assert.doesNotMatch(renderMessage({ ...options, policies: { [oldId]: "off" } }).html, /<img\b/);
  choices.setOverride(oldId, `${messageId}:img:${gif}`, false);
  const hidden = renderMessage(options).html;
  assert.doesNotMatch(hidden, /<img\b|giphy\.com|Load external image/);
  assert.match(hidden, /aria-label="Show GIF preview"/);
  assert.match(hidden, /<canvas/);
  assert.match(renderMessage({ message: { fileMime: "image/gif", body: "cat.gif" } }).html, /aria-label="Hide GIF preview"/);
});

test("regular images use icon controls and preserve the fitted attachment size when hidden", t => {
  installStorage(t);
  const message = { body: "cat.png", fileDisplayName: "cat.png", imageWidth: 612, imageHeight: 800 };
  const { html, choices } = renderMessage({ message });
  assert.match(html, /aria-label="Hide preview"/);
  assert.doesNotMatch(html, />Hide preview</);
  choices.setOverride(oldId, attachmentPreviewItem(messageId, attachment), false);
  const hidden = renderMessage({ message }).html;
  assert.match(hidden, /aria-label="Show image preview"/);
  assert.match(hidden, /width:306px;aspect-ratio:612 \/ 800/);
  assert.match(hidden, /<canvas/);
  assert.doesNotMatch(hidden, /<img\b|>Show image preview|>GIF</);

  const external = renderMessage({ global: "off", message: { body: url, imageMediaRequest: undefined } }).html;
  assert.match(external, /aria-label="Load external image"/);
  assert.doesNotMatch(external, /<img\b|picture\.png|>Load external image/);
});

test("hidden GIFs keep their measured or supplied aspect ratio", async t => {
  installStorage(t);
  const { rememberImageDimensions } = await vite.ssrLoadModule("/src/utils/directImageUrl.ts");
  const body = "https://media4.giphy.com/media/test/giphy.gif";
  rememberImageDimensions({ getAttribute: () => body, naturalWidth: 160, naturalHeight: 159 });
  const direct = renderMessage({ global: "off", message: { body, imageMediaRequest: undefined } });
  assert.match(direct.html, /width:160px;aspect-ratio:160 \/ 159/);
  const uploaded = renderMessage({ global: "off", message: {
    body: "wide.gif", fileMime: "image/gif", imageWidth: 320, imageHeight: 180,
  } });
  assert.match(uploaded.html, /width:320px;aspect-ratio:320 \/ 180/);
});

test("custom emoji use marker presence and respect the same media policy as ordinary images", t => {
  installStorage(t);
  // Node has no HTML template parser. Supply a single parsed image to exercise
  // the real sanitiser, HAST conversion and React renderer together.
  class ImageElement {
    localName = "img";
    namespaceURI = "http://www.w3.org/1999/xhtml";
    childNodes = [];
    attrs = new Map();
    hasAttribute(name) { return this.attrs.has(name); }
    getAttribute(name) { return this.attrs.get(name) ?? null; }
    setAttribute(name, value) { this.attrs.set(name, value); }
    get attributes() { return Array.from(this.attrs, ([name, value]) => ({ name, value })); }
  }
  const image = new ImageElement();
  image.setAttribute("src", "mxc://example.org/parrot");
  image.setAttribute("alt", "Parrot");
  image.setAttribute("height", "32");
  const ownerDocument = {
    createElement: () => new ImageElement(),
    createDocumentFragment: () => ({
      childNodes: [], querySelectorAll: () => [],
      append(node) { this.childNodes.push(node); this.firstElementChild = node; },
    }),
  };
  const document = { createElement: () => ({ content: { childNodes: [image], ownerDocument } }) };
  for (const [key, value] of Object.entries({ document, Node: { TEXT_NODE: 3 }, Element: ImageElement, HTMLElement: ImageElement })) {
    const previous = Object.getOwnPropertyDescriptor(globalThis, key);
    Object.defineProperty(globalThis, key, { configurable: true, value });
    t.after(() => previous ? Object.defineProperty(globalThis, key, previous) : delete globalThis[key]);
  }
  const message = { body: "Parrot", formattedBody: "<img>", imageMediaRequest: undefined };
  const render = global => renderMessage({ global, message }).html;
  assert.match(render("on"), /Hide image preview/);
  for (const value of ["", "false"]) {
    image.setAttribute("data-mx-emoticon", value);
    const visible = render("on");
    assert.match(visible, /aria-label="Hide Parrot"/);
    assert.doesNotMatch(visible, /Hide image preview/);
    assert.match(render("off"), /aria-label="Show Parrot"/);
  }
});

test("only confirmed notices receive special styling and edits lose announcement styling", t => {
  installStorage(t);
  const text = { body: "Maintenance", sender: "@admin:example.org", imageMediaRequest: undefined };
  const render = extra => renderMessage({ message: { ...text, ...extra } }).html;
  const server = render({ notice: "server" });
  assert.match(server, /<strong>Server notice<\/strong>/);
  assert.match(server, /@admin:example.org/);
  for (const message of [
    { body: "[Server notice] Maintenance" },
    { notice: "announcementCandidate", role: "administrator" },
    { notice: "announcementCandidate", edited: true },
  ]) {
    const html = render(message);
    assert.match(html, /Maintenance/);
    assert.doesNotMatch(html, /<strong>(Server notice|Room announcement)<\/strong>/);
  }
});

test("upgraded history checks each original room for attachments, captions and embeds", (t) => {
  installStorage(t);
  const options = {
    policies: { [roomId]: "on", [oldId]: "off", [olderId]: "on" },
    metadata: [old, { ...old, id: olderId }],
  };
  const hidden = renderMessage(options).html;
  assert.match(hidden, /Show image preview/);
  assert.match(hidden, /Load external image/);
  assert.doesNotMatch(hidden, /<img\b|rel="preload"|data-pax-open-image-viewer|Hide preview/);
  const link = renderMessage({ ...options, message: { body: "https://youtu.be/abcdefghijk" } }).html;
  assert.match(link, /Show link preview/);
  assert.doesNotMatch(link, /<iframe/);

  for (const source of [olderId, null]) {
    const visible = renderMessage({ ...options, source }).html;
    assert.match(visible, /Hide preview/);
    assert.match(visible, /Hide image preview/);
    assert.ok(visible.includes(`src="${url}"`));
  }
  const opposite = { policies: { [roomId]: "off", [oldId]: "on" } };
  assert.match(renderMessage(opposite).html, /Hide preview/);
  assert.ok(renderMessage(opposite).html.includes(`src="${url}"`));
  assert.match(renderMessage({ ...opposite, source: null }).html, /Show image preview/);
});

test("history uses the original join rule and requires known unencrypted state for web images", (t) => {
  installStorage(t);
  const policies = { [roomId]: "on", [oldId]: "private" };
  for (const metadata of [[old], [], [{ id: oldId }]]) {
    const { html } = renderMessage({ policies, metadata });
    assert.match(html, /Show image preview/);
    assert.match(html, /Load external image/);
    assert.doesNotMatch(html, /<img\b|rel="preload"/);
  }
  for (const isEncrypted of [true, undefined, false]) {
    const { html } = renderMessage({ policies, metadata: [{ id: oldId, joinRule: "invite", isEncrypted }] });
    assert.match(html, /Hide preview/);
    assert.equal(html.includes(`src="${url}"`), isEncrypted === false);
  }
});

test("hidden items stay hidden after reopening, scoped to the account, source, event and media", (t) => {
  const stored = installStorage(t);
  const { choices } = renderMessage();
  const item = attachmentPreviewItem(messageId, attachment);
  choices.setOverride(oldId, item, false);
  choices.setOverride(oldId, `${messageId}:img:${url}`, false);
  const hidden = renderMessage().html;
  assert.match(hidden, /Show image preview/);
  assert.match(hidden, /Load external image/);
  assert.doesNotMatch(hidden, /<img\b|rel="preload"/);
  assert.equal(stored.size, 2);
  assert.doesNotMatch(JSON.stringify([...stored]), /example\.org|picture\.png|mxc:|\$message/);
  for (const options of [
    { source: null },
    { account: "@other:example.org" },
    { message: { eventId: "$other" } },
    { message: { imageMediaRequest: { source: { file: { url: "mxc://example.org/different" } } } } },
  ]) {
    assert.match(renderMessage(options).html, /Hide preview/);
  }
  choices.setOverride(oldId, item, true);
  assert.match(renderMessage({ global: "off" }).html, /Hide preview/);
  assert.match(renderMessage({ global: "off" }).html, /Load external image/);
});

test("a saved external reveal cannot cause an automatic request with unknown or encrypted history", (t) => {
  installStorage(t);
  const { choices } = renderMessage();
  choices.setOverride(oldId, `${messageId}:img:${url}`, true);
  for (const metadata of [[], [{ ...old, isEncrypted: true }], [{ ...old, isEncrypted: undefined }]]) {
    const { html } = renderMessage({ metadata });
    assert.match(html, /Load external image/);
    assert.doesNotMatch(html, /<img\b|rel="preload"/);
  }
});

test("choices survive a full or cleared webview store and rapid toggles", async (t) => {
  const storage = installStorage(t);
  globalThis.window = {};
  globalThis.isTauri = true;
  t.after(() => {
    delete globalThis.window;
    delete globalThis.isTauri;
  });
  const disk = {};
  mockIPC(async (command, args) => {
    assert.equal(args.expectedUserId, user);
    if (command === "get_media_preview_choices") return { ...disk };
    assert.equal(command, "set_media_preview_choice");
    assert.match(args.key, /^pax_preview_v1:[0-9a-f-]{36}$/);
    // Let a later click overtake the first one if writes aren't serialized.
    if (args.visible) await new Promise(resolve => setTimeout(resolve, 5));
    disk[args.key] = args.visible;
  });

  const { choices } = renderMessage();
  const image = attachmentPreviewItem(messageId, attachment);
  // Even an existing local "show" must not shadow a newer native "hide".
  storage.set(previewChoiceKey(user, oldId, image), "show");
  localStorage.setItem = () => { throw new Error("Quota exceeded"); };
  choices.setOverride(oldId, image, false);
  choices.setOverride(oldId, `${messageId}:img:${url}`, true);
  const link = "https://youtu.be/abcdefghijk";
  choices.setOverride(oldId, `${messageId}:embed:${link}`, true);
  choices.setOverride(oldId, `${messageId}:embed:${link}`, false);
  const saved = await loadPreviewChoices(user);
  assert.equal(Object.keys(saved).length, 3);
  assert.match(renderMessage({ saved }).html, /Show image preview/);
  storage.clear();

  const pending = renderMessage({ saved: null }).html;
  assert.doesNotMatch(pending, /<img\b|rel="preload"|Hide preview/);
  const reopened = renderMessage({ saved }).html;
  assert.match(reopened, /Show image preview/);
  const revealed = renderMessage({ saved, global: "off" }).html;
  assert.match(revealed, /data-pax-open-image-viewer/);
  assert.doesNotMatch(revealed, /src="https?:|rel="preload"/);
  assert.match(renderMessage({ saved, message: { body: link } }).html, /Show link preview/);
  for (const metadata of [[], [{ ...old, isEncrypted: true }]]) {
    assert.doesNotMatch(renderMessage({ saved, metadata }).html, /<img\b|rel="preload"/);
  }
});

test("reopened audio, video and sticker previews respect both saved choices", (t) => {
  installStorage(t);
  for (const [fields, hidden] of [
    [{ videoMediaRequest: attachment, videoThumbnailRequest: { source: { url: "mxc://test/still" } } }, /Show video preview/],
    [{ fileMediaRequest: attachment, fileMime: "audio/ogg" }, /Show audio preview/],
    [{ imageMediaRequest: attachment, sticker: true }, /Show sticker/],
  ]) {
    const eventId = `$event-${Object.keys(fields)[0]}`;
    const message = { eventId, body: "", imageMediaRequest: undefined, ...fields };
    const item = attachmentPreviewItem(eventId, attachment);
    renderMessage({ message }).choices.setOverride(oldId, item, false);
    const hiddenHtml = renderMessage({ message }).html;
    assert.match(hiddenHtml, hidden);
    assert.doesNotMatch(hiddenHtml, /<video|<audio|mxc:\/\/test\/still/);
    renderMessage({ message }).choices.setOverride(oldId, item, true);
    assert.match(renderMessage({ message, global: "off" }).html, /Hide preview/);
  }
});

test("a hidden feed preview stays hidden when the subscription resolves after restart", (t) => {
  installStorage(t);
  function renderArticle(previewFeedUrl, global = null) {
    const candidate = { url: "https://example.org/article", headline: "Story", hostname: "example.org", previewFeedUrl };
    let actions;
    function Article() {
      actions = useRssArticlePreview(candidate, messageId);
      return h(RssArticleCard, {
        candidate, preview: actions.preview, onReveal: actions.reveal, onHide: actions.hide,
        sender: "Feed", postedAt: "Yesterday",
      });
    }
    const html = renderToStaticMarkup(h(ThemeProvider, null,
      h(MediaPreviewPreferences, { userId: user, choices: {}, config: { global, rooms: {} } },
        h(RoomMediaScope, { roomId, isEncrypted: true }, h(Article)))));
    return { html, actions };
  }

  const disabled = renderArticle(undefined, { media_previews: "off" });
  assert.match(disabled.html, /aria-label="Load external preview"/);
  const first = renderArticle();
  assert.match(first.html, /aria-label="Hide preview"/);
  first.actions.hide();
  const reopened = renderArticle("https://example.org/feed");
  assert.match(reopened.html, /aria-label="Load external preview"/);
  assert.doesNotMatch(reopened.html, />Load external preview</);
  assert.doesNotMatch(reopened.html, /<img\b|rel="preload"/);
  reopened.actions.reveal();
  assert.match(renderArticle().html, /aria-label="Hide preview"/);
});

test("chat YouTube links reserve the player space without creating an iframe or bypassing privacy", (t) => {
  installStorage(t);
  for (const body of [
    "https://www.youtube.com/watch?v=abcdefghijk",
    "https://youtu.be/abcdefghijk?t=1m30s",
    "https://youtube.com/shorts/abcdefghijk",
    "https://youtube.com/live/abcdefghijk",
    "https://youtube.com/embed/abcdefghijk?start=42",
  ]) {
    const message = { body, imageMediaRequest: undefined };
    const { html } = renderMessage({ message });
    assert.match(html, /aria-label="Play YouTube video"/);
    assert.match(html, /height:270px/);
    assert.doesNotMatch(html, /<iframe|i\.ytimg\.com/);
    const hidden = renderMessage({ message, metadata: [{ ...old, isEncrypted: true }] }).html;
    assert.match(hidden, /Load external preview/);
    assert.doesNotMatch(hidden, /<iframe|aria-label="Play |i\.ytimg\.com/);
    const embed = resolveEmbed(body);
    assert.equal(embed.youtubeId, "abcdefghijk");
    const params = new URL(embed.src).searchParams;
    assert.equal(params.get("autoplay"), "1");
    assert.equal(params.get("enablejsapi"), "1");
    assert.equal(params.get("start"), body.includes("1m30s") ? "90" : body.includes("start=42") ? "42" : null);
  }
  const other = renderMessage({ message: { body: "https://vimeo.com/123456", imageMediaRequest: undefined } });
  assert.match(other.html, /<iframe/);
});

test("YouTube RSS cards show video details and wait for play before embedding", () => {
  function card(url, hidden = false) {
    return renderToStaticMarkup(h(ThemeProvider, null, h(RssArticleCard, {
      candidate: { url, hostname: "youtube.com", headline: "Short...", siteName: "Channel" },
      preview: hidden ? null : {
        title: "Full video title - YouTube", description: "Episode highlights", authors: ["Channel"],
        image: "https://example.org/poster.jpg",
      },
      onReveal: hidden ? () => {} : undefined,
      onHide: hidden ? undefined : () => {},
      sender: "Feed", postedAt: "Today",
    })));
  }
  for (const url of ["https://www.youtube.com/watch?v=abcdefghijk", "https://youtu.be/abcdefghijk"]) {
    const html = card(url);
    assert.match(html, /aria-label="Play Full video title"/);
    assert.match(html, />Channel<\/strong>/);
    assert.match(html, /Episode highlights/);
    assert.doesNotMatch(html, /src="(?:data:|https:)/);
    assert.doesNotMatch(html, /<iframe|Short\.\.\./);
    assert.doesNotMatch(card(url, true), /<iframe|<img|aria-label="Play /);
  }
  assert.doesNotMatch(card("https://youtube.com/@channel"), /aria-label="Play /);
});
