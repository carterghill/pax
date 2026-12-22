import assert from "node:assert/strict";
import { existsSync, mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import {
  compareSemver,
  editDescription,
  isHigherVersion,
  normalizeVersionInput,
  parseSemver,
  promptVersion,
  updateAppleProjectVersion,
  updateCargoLockVersion,
  updateCargoTomlVersion,
  updateVersionFiles,
} from "./release.mjs";

test("the locked Tauri API and Rust crate share a major and minor version", () => {
  const npmLock = JSON.parse(readFileSync(new URL("../package-lock.json", import.meta.url), "utf8"));
  const cargoLock = readFileSync(new URL("../src-tauri/Cargo.lock", import.meta.url), "utf8");
  const api = npmLock.packages["node_modules/@tauri-apps/api"].version;
  const crate = cargoLock.match(/^name = "tauri"\r?\nversion = "([^"]+)"/m)?.[1];
  assert.ok(crate, "Missing tauri in Cargo.lock");
  const majorMinor = (version) => version.split(".").slice(0, 2).join(".");
  assert.equal(majorMinor(api), majorMinor(crate), `@tauri-apps/api ${api} and tauri ${crate} must match`);
});

test("editDescription preserves pasted Markdown and removes the temporary file", () => {
  let file;
  const description = editDescription((command, args, options) => {
    assert.equal(command, "vim");
    assert.equal(options.stdio, "inherit");
    assert.ok(args.includes("set paste showmode"));
    assert.ok(args.includes("startinsert"));
    file = args.at(-1);
    writeFileSync(file, "    code\r\n\r\n- Café\r\n  - Nested\r\n");
    return { status: 0 };
  });
  assert.equal(description, "    code\n\n- Café\n  - Nested");
  assert.equal(existsSync(file), false);
});

test("editDescription cancels on an empty description or a failed Vim exit", () => {
  assert.throws(() => editDescription(() => ({ status: 0 })), /description is required/);
  let file;
  assert.throws(() => editDescription((_, args) => {
    file = args.at(-1);
    writeFileSync(file, "Draft");
    return { status: 1 };
  }), /Release cancelled/);
  assert.equal(existsSync(file), false);
});

test("editDescription explains how to resolve a missing Vim executable", () => {
  assert.throws(() => editDescription(() => ({ error: { code: "ENOENT" } })), /vim is on PATH/);
});

test("parseSemver and normalizeVersionInput handle standard and prerelease versions", () => {
  assert.equal(normalizeVersionInput(" v1.2.3 "), "1.2.3");
  assert.deepEqual(parseSemver("0.1.0"), {
    raw: "0.1.0",
    major: 0,
    minor: 1,
    patch: 0,
    prerelease: [],
  });
  assert.deepEqual(parseSemver("v1.2.3-beta.10"), {
    raw: "1.2.3-beta.10",
    major: 1,
    minor: 2,
    patch: 3,
    prerelease: ["beta", "10"],
  });
  assert.equal(parseSemver("01.2.3"), null);
  assert.equal(parseSemver("1.2"), null);
  assert.equal(parseSemver("not-a-version"), null);
});

test("promptVersion warns and asks before accepting equal or lower versions", async (t) => {
  const warn = t.mock.method(console, "warn", () => {});
  for (const version of ["1.0.0", "0.9.0"]) {
    const answers = [version, "y"];
    const question = t.mock.fn(() => answers.shift());
    assert.equal(await promptVersion({ question }, "1.0.0"), version);
    assert.match(question.mock.calls[1].arguments[0], /anyway\? \[y\/N\]/);
  }
  assert.equal(warn.mock.callCount(), 2);
  assert.match(warn.mock.calls[0].arguments[0], /the same as/);
  assert.match(warn.mock.calls[1].arguments[0], /lower than/);
});

test("declining or pressing Enter returns to version entry", async (t) => {
  t.mock.method(console, "warn", () => {});
  for (const reply of ["n", ""]) {
    const answers = ["0.9.0", reply, "1.0.1"];
    const question = () => answers.shift();
    assert.equal(await promptVersion({ question }, "1.0.0"), "1.0.1");
  }
});

test("isHigherVersion enforces strictly higher SemVer ordering", () => {
  assert.equal(isHigherVersion("0.1.1", "0.1.0"), true);
  assert.equal(isHigherVersion("0.2.0", "0.1.9"), true);
  assert.equal(isHigherVersion("1.0.0", "0.99.99"), true);
  assert.equal(isHigherVersion("1.0.0", "1.0.0-beta.2"), true);
  assert.equal(isHigherVersion("1.0.0-beta.10", "1.0.0-beta.2"), true);

  assert.equal(isHigherVersion("0.1.0", "0.1.0"), false);
  assert.equal(isHigherVersion("0.0.9", "0.1.0"), false);
  assert.equal(isHigherVersion("1.0.0-rc.1", "1.0.0"), false);
  assert.equal(compareSemver("0.2.0", "0.10.0"), -1);
});

test("Cargo.toml, Cargo.lock, and Apple project.yml version updaters only touch Pax", () => {
  const cargoToml = `[package]\nname = "pax"\nversion = "0.1.0"\n\n[dependencies]\nserde = { version = "1.0.0" }\n`;
  assert.equal(
    updateCargoTomlVersion(cargoToml, "0.2.0"),
    `[package]\nname = "pax"\nversion = "0.2.0"\n\n[dependencies]\nserde = { version = "1.0.0" }\n`,
  );

  const cargoLock = `[[package]]\nname = "other"\nversion = "0.1.0"\n\n[[package]]\nname = "pax"\nversion = "0.1.0"\n`;
  assert.equal(
    updateCargoLockVersion(cargoLock, "0.2.0"),
    `[[package]]\nname = "other"\nversion = "0.1.0"\n\n[[package]]\nname = "pax"\nversion = "0.2.0"\n`,
  );

  const projectYml = `      info:\n        CFBundleVersion: "0.1.0"\n`;
  assert.equal(
    updateAppleProjectVersion(projectYml, "0.2.0"),
    `      info:\n        CFBundleVersion: "0.2.0"\n`,
  );
});

test("updateVersionFiles updates all manifest and lock files consistently", () => {
  const dir = mkdtempSync(join(tmpdir(), "pax-release-test-"));
  try {
    mkdirSync(join(dir, "src-tauri/gen/apple"), { recursive: true });
    writeFileSync(join(dir, "package.json"), JSON.stringify({ name: "pax", version: "0.1.0" }, null, 2) + "\n");
    writeFileSync(
      join(dir, "package-lock.json"),
      JSON.stringify({ name: "pax", version: "0.1.0", packages: { "": { name: "pax", version: "0.1.0" } } }, null, 2) + "\n",
    );
    writeFileSync(join(dir, "src-tauri/tauri.conf.json"), JSON.stringify({ productName: "pax", version: "0.1.0" }, null, 2) + "\n");
    writeFileSync(join(dir, "src-tauri/Cargo.toml"), `[package]\nname = "pax"\nversion = "0.1.0"\n`);
    writeFileSync(join(dir, "src-tauri/Cargo.lock"), `[[package]]\nname = "pax"\nversion = "0.1.0"\n`);
    writeFileSync(join(dir, "src-tauri/gen/apple/project.yml"), `        CFBundleVersion: "0.1.0"\n`);

    const updated = updateVersionFiles(dir, "0.2.0");
    assert.deepEqual(updated, [
      "package.json",
      "package-lock.json",
      "src-tauri/tauri.conf.json",
      "src-tauri/Cargo.toml",
      "src-tauri/Cargo.lock",
      "src-tauri/gen/apple/project.yml",
    ]);

    assert.equal(JSON.parse(readFileSync(join(dir, "package.json"), "utf8")).version, "0.2.0");
    const lock = JSON.parse(readFileSync(join(dir, "package-lock.json"), "utf8"));
    assert.equal(lock.version, "0.2.0");
    assert.equal(lock.packages[""].version, "0.2.0");
    assert.equal(JSON.parse(readFileSync(join(dir, "src-tauri/tauri.conf.json"), "utf8")).version, "0.2.0");
    assert.match(readFileSync(join(dir, "src-tauri/Cargo.toml"), "utf8"), /version = "0\.2\.0"/);
    assert.match(readFileSync(join(dir, "src-tauri/Cargo.lock"), "utf8"), /version = "0\.2\.0"/);
    assert.match(readFileSync(join(dir, "src-tauri/gen/apple/project.yml"), "utf8"), /CFBundleVersion: "0\.2\.0"/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
