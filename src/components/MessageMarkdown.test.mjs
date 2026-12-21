import assert from "node:assert/strict";
import { after, test } from "node:test";
import { createElement as h } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer } from "vite";
import { shouldAutoFetchExternalPreview } from "../utils/mediaPreviewConfig.ts";

// Load the TSX through the app's bundler without opening any network listeners.
const vite = await createServer({
  configFile: false,
  esbuild: { jsx: "automatic" },
  server: { middlewareMode: true, ws: false, watch: null },
  optimizeDeps: { noDiscovery: true },
});
after(() => vite.close());
const { default: MessageMarkdown } = await vite.ssrLoadModule("/src/components/MessageMarkdown.tsx");
const { ThemeProvider } = await vite.ssrLoadModule("/src/theme/ThemeContext.tsx");
const { MediaPreviewContext, RoomMediaScope } = await vite.ssrLoadModule("/src/context/MediaPreviewContext.tsx");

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

test("revealing one image leaves other images in the message hidden", () => {
  const other = "https://example.org/other.gif";
  const html = render(`${url} ${other}`, { isEncrypted: true, revealed: true });
  assert.ok(html.includes(`src="${url}"`));
  assert.ok(!html.includes(`src="${other}"`));
  assert.match(html, /Load external image/);
});
