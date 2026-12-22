import assert from "node:assert/strict";
import { after, test } from "node:test";
import { createElement as h } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer } from "vite";

const vite = await createServer({
  configFile: false,
  esbuild: { jsx: "automatic" },
  server: { middlewareMode: true, ws: false, watch: null },
  optimizeDeps: { noDiscovery: true },
});
after(() => vite.close());
const { ThemeProvider } = await vite.ssrLoadModule("/src/theme/ThemeContext.tsx");
const { MediaPreviewProvider, MediaPreviewPreferences } = await vite.ssrLoadModule("/src/context/MediaPreviewContext.tsx");
const { default: MediaPreviewSettings } = await vite.ssrLoadModule("/src/components/MediaPreviewSettings.tsx");

const userId = "@me:example.org";
const roomId = "!r:example.org";
const global = { media_previews: "private", invite_avatars: "off" };

function render(config, roomId) {
  const panel = h(MediaPreviewSettings, { roomId });
  return renderToStaticMarkup(h(ThemeProvider, null,
    h(MediaPreviewProvider, { userId },
      config ? h(MediaPreviewPreferences, { userId, config, choices: {} }, panel) : panel)));
}

test("settings wait for sync before offering the global policy and independent avatar toggle", () => {
  const pending = render();
  assert.match(pending, /Waiting for media settings/);
  assert.doesNotMatch(pending, /<input/);
  const panel = render({ global, rooms: {} });
  assert.match(panel, /<input(?=[^>]*checked)(?=[^>]*value="private")/);
  assert.match(panel, /<input(?=[^>]*type="checkbox")(?![^>]*checked)/);
  assert.doesNotMatch(panel, /Use global setting/);
});

test("room settings can inherit or explicitly match the global policy without changing avatars", () => {
  const inherited = render({ global, rooms: { [roomId]: { invite_avatars: "on" } } }, roomId);
  assert.match(inherited, /<input(?=[^>]*checked)(?=[^>]*value="inherit")/);
  assert.doesNotMatch(inherited, /type="checkbox"/);
  const explicit = render({ global, rooms: { [roomId]: { media_previews: "private" } } }, roomId);
  assert.match(explicit, /<input(?=[^>]*checked)(?=[^>]*value="private")/);
  assert.match(explicit, /Use global setting/);
});
