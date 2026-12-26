import assert from "node:assert/strict";
import { after, test } from "node:test";
import { createElement as h } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer } from "vite";

const vite = await createServer({
  configFile: false, esbuild: { jsx: "automatic" },
  server: { middlewareMode: true, ws: false, watch: null },
  optimizeDeps: { noDiscovery: true },
});
after(() => vite.close());
const { ThemeProvider } = await vite.ssrLoadModule("/src/theme/ThemeContext.tsx");
const { InstallationPanel, default: Gate } = await vite.ssrLoadModule("/src/components/AppImageLauncher.tsx");
const render = panel => renderToStaticMarkup(h(ThemeProvider, null, panel));
function view(mode, startup = true, extra = {}) {
  const preview = {
    mode, source: "/Downloads/Pax.AppImage", image: "/Applications/Pax.AppImage",
    version: "1.0.0", installedVersion: "1.2.0", desktop: "pax.desktop",
    current: "Exec=/old/pax", proposed: "Exec=/new/pax", ...extra,
  };
  return render(h(InstallationPanel, { preview, startup, onChange() {} }));
}

test("startup and settings show the original launcher before offering installation", () => {
  for (const startup of [true, false]) {
    const html = view("install", startup);
    assert.match(html, /Exec=\/old\/pax.*Install Pax/s);
    assert.match(html, /Exec=\/new\/pax/);
    assert.doesNotMatch(html, /without installing/);
  }
});
test("duplicate installers prioritize opening, then reinstalling, then removing the user installation", () => {
  for (const mode of ["same", "update", "downgrade"]) {
    const html = view(mode);
    assert.match(html, /Open installed Pax and delete installer.*Reinstall Pax….*Uninstall Pax for this user…/s);
    assert.match(html, /\/Downloads\/Pax.AppImage/);
    assert.match(html, /\/Applications\/Pax.AppImage/);
    assert.doesNotMatch(html, /without installing|Remove system package|Confirm reinstall/);
  }
  assert.match(view("downgrade"), /newer Pax is installed/);
  assert.match(view("update"), /newer version/);
});
test("unknown destinations allow one launch without installation", () => {
  const html = view("conflict");
  assert.match(html, /Run once without installing/);
  assert.doesNotMatch(html, /Install Pax|Uninstall Pax|delete installer/);
});
test("repair and uninstall belong to the managed installation", () => {
  assert.match(view("installed", false), /Uninstall AppImage.*Repair installation/s);
  assert.doesNotMatch(view("external", false), /Uninstall AppImage|Repair installation/);
});
test("non-AppImage environments do not gate the app", () => {
  assert.match(render(h(Gate, null, h("main", null, "Sign in"))), /Sign in/);
});

test("migration leaves the system package alone until the installed AppImage starts", () => {
  const system = { manager: "Debian", version: "0.1.0", desktop: "Exec=/usr/bin/pax" };
  for (const mode of ["install", "migrate"]) {
    const html = view(mode, true, { system });
    assert.match(html, /Switch to the Pax AppImage\?/);
    assert.doesNotMatch(html, /Pax is already installed/);
    assert.match(html, /Exec=\/usr\/bin\/pax/);
    assert.match(html, /Keep existing and quit/);
    assert.match(html, /Switch to AppImage/);
    assert.doesNotMatch(html, /Remove system package/);
  }
  const after = view("installed", true, { system, ownedEntry: true, offerRemoval: true });
  assert.match(after, /Your AppImage is ready/);
  assert.match(after, />Keep both<.*>Authorize \.deb removal/is);
  assert.match(after, /for all users/);
  assert.doesNotMatch(after, /autofocus/i);
  assert.doesNotMatch(view("installed", false, { system, ownedEntry: true }), /autofocus/i);
  assert.doesNotMatch(after, /Uninstall AppImage|Run without installing/);
  assert.doesNotMatch(view("installed", false, { system, ownedEntry: false }), /Remove system package/);
});

test("duplicate installer explains which version a pinned shortcut will open after uninstall", () => {
  const html = view("same", true, {
    ownedEntry: true,
    system: { manager: "Debian", version: "0.1.0", desktop: "Exec=pax" },
  });
  assert.match(html, /Uninstall AppImage only/);
  assert.match(html, /Debian package .*0\.1\.0.*pinned Pax shortcut will open that version/);
  assert.doesNotMatch(html, /Uninstall Pax for this user|Remove system package/);
  assert.doesNotMatch(view("same"), /pinned Pax shortcut/);
});
