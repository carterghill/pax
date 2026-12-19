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
