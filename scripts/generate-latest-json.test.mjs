import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { buildLatestManifest } from "./generate-latest-json.mjs";

test("buildLatestManifest combines standard and custom variant targets", () => {
  const dir = mkdtempSync(join(tmpdir(), "pax-latest-json-test-"));
  try {
    writeFileSync(join(dir, "pax_0.2.0_x64-setup.exe"), "exe");
    writeFileSync(join(dir, "pax_0.2.0_x64-setup.exe.sig"), "SIG_STD\n");
    writeFileSync(
      join(dir, "updater-windows-x86_64.json"),
      JSON.stringify({
        target: "windows-x86_64",
        file: "pax_0.2.0_x64-setup.exe",
        sigFile: "pax_0.2.0_x64-setup.exe.sig",
      }),
    );

    writeFileSync(join(dir, "pax_0.2.0_x64-nvenc-setup.exe"), "exe");
    writeFileSync(join(dir, "pax_0.2.0_x64-nvenc-setup.exe.sig"), "SIG_NVENC\n");
    writeFileSync(
      join(dir, "updater-windows-x86_64-nvenc.json"),
      JSON.stringify({
        target: "windows-x86_64-nvenc",
        file: "pax_0.2.0_x64-nvenc-setup.exe",
        sigFile: "pax_0.2.0_x64-nvenc-setup.exe.sig",
      }),
    );

    writeFileSync(join(dir, "pax_0.2.0_amd64.AppImage"), "appimage");
    writeFileSync(join(dir, "pax_0.2.0_amd64.AppImage.sig"), "SIG_LINUX\n");
    writeFileSync(
      join(dir, "updater-linux-x86_64.json"),
      JSON.stringify({
        target: "linux-x86_64",
        file: "pax_0.2.0_amd64.AppImage",
        sigFile: "pax_0.2.0_amd64.AppImage.sig",
      }),
    );

    const manifest = buildLatestManifest({
      version: "0.2.0",
      notes: "Added auto-updates",
      pubDate: "2026-12-19T00:00:00.000Z",
      repo: "carterghill/pax",
      tag: "v0.2.0",
      artifactsDir: dir,
    });

    assert.deepEqual(manifest, {
      version: "0.2.0",
      notes: "Added auto-updates",
      pub_date: "2026-12-19T00:00:00.000Z",
      platforms: {
        "linux-x86_64": {
          signature: "SIG_LINUX",
          url: "https://github.com/carterghill/pax/releases/download/v0.2.0/pax_0.2.0_amd64.AppImage",
        },
        "windows-x86_64": {
          signature: "SIG_STD",
          url: "https://github.com/carterghill/pax/releases/download/v0.2.0/pax_0.2.0_x64-setup.exe",
        },
        "windows-x86_64-nvenc": {
          signature: "SIG_NVENC",
          url: "https://github.com/carterghill/pax/releases/download/v0.2.0/pax_0.2.0_x64-nvenc-setup.exe",
        },
      },
    });
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("buildLatestManifest throws if a signature file is missing", () => {
  const dir = mkdtempSync(join(tmpdir(), "pax-latest-json-missing-"));
  try {
    writeFileSync(join(dir, "pax_0.2.0_aarch64.app.tar.gz"), "tar");
    writeFileSync(
      join(dir, "updater-darwin-aarch64.json"),
      JSON.stringify({
        target: "darwin-aarch64",
        file: "pax_0.2.0_aarch64.app.tar.gz",
        sigFile: "pax_0.2.0_aarch64.app.tar.gz.sig",
      }),
    );

    assert.throws(
      () =>
        buildLatestManifest({
          version: "0.2.0",
          notes: "",
          repo: "carterghill/pax",
          tag: "v0.2.0",
          artifactsDir: dir,
        }),
      /Updater signature missing/,
    );
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("desktop releases use six bundles and migrate both legacy NVENC targets", (t) => {
  const dir = mkdtempSync(join(tmpdir(), "pax-desktop-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const build = () => buildLatestManifest({
    version: "1.2.3", tag: "v1.2.3", repo: "carterghill/pax",
    artifactsDir: dir, requireDesktopAssets: true,
  });
  const put = (name, content = "data") => writeFileSync(join(dir, name), content);
  const add = (target, suffix) => {
    const file = "pax_1.2.3_" + suffix;
    const sigFile = file + ".sig";
    put(file);
    put(sigFile);
    put(`updater-${target}.json`, JSON.stringify({ target, file, sigFile }));
  };
  add("darwin-aarch64", "aarch64.app.tar.gz");
  add("darwin-x86_64", "x86_64.app.tar.gz");
  add("linux-aarch64", "aarch64.AppImage");
  add("linux-x86_64", "amd64.AppImage");
  add("windows-aarch64", "arm64-setup.exe");
  put("pax_1.2.3_aarch64.dmg");
  assert.throws(build, /x86_64\.dmg/);
  put("pax_1.2.3_x86_64.dmg");
  assert.throws(build, /Missing updater targets: windows-x86_64/);
  add("windows-x86_64", "x64-setup.exe");
  const { platforms } = build();
  assert.equal(Object.keys(platforms).length, 8);
  for (const [arch, label] of [["x86_64", "x64"], ["aarch64", "arm64"]]) {
    const file = `pax_1.2.3_${label}-setup.exe`;
    const target = `windows-${arch}`;
    assert.ok(platforms[target].url.endsWith(`/${file}`));
    assert.deepEqual(platforms[`${target}-nvenc`], platforms[target]);
    rmSync(join(dir, file));
    assert.throws(build, { message: `Missing or empty release artifact: ${file}` });
    put(file);
  }
  add("windows-x86_64-nvenc", "x64-nvenc-setup.exe");
  assert.throws(build, /Unexpected release files for windows-x86_64-nvenc/);
  rmSync(join(dir, "updater-windows-x86_64-nvenc.json"));
  add("darwin-x86_64", "aarch64.app.tar.gz");
  assert.throws(build, /Unexpected release files for darwin-x86_64/);
});
