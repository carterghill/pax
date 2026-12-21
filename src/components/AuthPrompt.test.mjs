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
  plugins: [{
    name: "inline-dialog",
    // Render the form in place without the dialog's browser-only portal.
    load(id) {
      if (id.endsWith("/components/Dialog.tsx")) return "export default ({ children }) => children";
    },
  }],
});
after(() => vite.close());
const { default: AuthPrompt } = await vite.ssrLoadModule("/src/components/AuthPrompt.tsx");
const { ThemeProvider } = await vite.ssrLoadModule("/src/theme/ThemeContext.tsx");
const email = "alice@example.org";

function render(kind, details) {
  const prompt = { kind, details, reply: "test-answer" };
  return renderToStaticMarkup(h(ThemeProvider, null, h(AuthPrompt, { prompt, onDone() {} })));
}

test("email registration only asks users to follow a link for link verification", () => {
  assert.doesNotMatch(render("email", false), /link/i);
  const link = render("verify", email);
  assert.ok(link.includes(email));
  assert.match(link, /verification link/);
  assert.doesNotMatch(link, /<input/);
});

test("code verification identifies the destination, requires a code and reports a retry", () => {
  const details = { email, origin: "https://verify.example.org", retry: false };
  const code = render("emailCode", details);
  assert.ok(code.includes(email) && code.includes(details.origin));
  assert.match(code, /<input[^>]*autocomplete="one-time-code"/i);
  assert.match(code, /<button type="submit"[^>]*disabled/);
  assert.doesNotMatch(code, /role="alert"|verification link/);
  assert.match(render("emailCode", { ...details, retry: true }), /role="alert"/);
});
