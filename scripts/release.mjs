import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline/promises";
import { pathToFileURL } from "node:url";

const SEMVER_RE =
  /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-((?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*)(?:\.(?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*))*))?$/;

const PLACEHOLDER_PUBKEY = "REPLACE_WITH_YOUR_TAURI_UPDATER_PUBLIC_KEY";

export function normalizeVersionInput(raw) {
  return raw.trim().replace(/^v/i, "");
}

export function parseSemver(input) {
  const normalized = normalizeVersionInput(input);
  const match = SEMVER_RE.exec(normalized);
  if (!match) return null;
  return {
    raw: normalized,
    major: Number(match[1]),
    minor: Number(match[2]),
    patch: Number(match[3]),
    prerelease: match[4] ? match[4].split(".") : [],
  };
}

export function compareSemver(a, b) {
  const pa = typeof a === "string" ? parseSemver(a) : a;
  const pb = typeof b === "string" ? parseSemver(b) : b;
  if (!pa || !pb) throw new Error("Invalid semantic version");

  if (pa.major !== pb.major) return pa.major > pb.major ? 1 : -1;
  if (pa.minor !== pb.minor) return pa.minor > pb.minor ? 1 : -1;
  if (pa.patch !== pb.patch) return pa.patch > pb.patch ? 1 : -1;

  const aPre = pa.prerelease;
  const bPre = pb.prerelease;
  if (aPre.length === 0 && bPre.length === 0) return 0;
  if (aPre.length === 0) return 1;
  if (bPre.length === 0) return -1;

  const len = Math.max(aPre.length, bPre.length);
  for (let i = 0; i < len; i++) {
    if (i >= aPre.length) return -1;
    if (i >= bPre.length) return 1;
    const ai = aPre[i];
    const bi = bPre[i];
    if (ai === bi) continue;
    const aNum = /^\d+$/.test(ai);
    const bNum = /^\d+$/.test(bi);
    if (aNum && bNum) return Number(ai) > Number(bi) ? 1 : -1;
    if (aNum) return -1;
    if (bNum) return 1;
    return ai > bi ? 1 : -1;
  }
  return 0;
}

export function isHigherVersion(next, current) {
  const parsedNext = parseSemver(next);
  const parsedCurrent = parseSemver(current);
  if (!parsedNext || !parsedCurrent) return false;
  return compareSemver(parsedNext, parsedCurrent) > 0;
}

export function updateCargoTomlVersion(content, nextVersion) {
  const packageSection = /^(\[package\][\s\S]*?^version\s*=\s*")([^"]+)(")/m;
  if (!packageSection.test(content)) {
    throw new Error("Could not locate [package] version in Cargo.toml");
  }
  return content.replace(packageSection, `$1${nextVersion}$3`);
}

export function updateCargoLockVersion(content, nextVersion) {
  const paxPackage = /(\[\[package\]\]\r?\nname = "pax"\r?\nversion = ")([^"]+)(")/;
  if (!paxPackage.test(content)) {
    throw new Error('Could not locate [[package]] name = "pax" in Cargo.lock');
  }
  return content.replace(paxPackage, `$1${nextVersion}$3`);
}

export function updateAppleProjectVersion(content, nextVersion) {
  return content.replace(
    /^(\s*CFBundleVersion:\s*")([^"]+)(")/m,
    `$1${nextVersion}$3`,
  );
}

export function updateVersionFiles(rootDir, nextVersion) {
  const updated = [];

  const updateJson = (relPath, mutate) => {
    const absPath = join(rootDir, relPath);
    if (!existsSync(absPath)) return;
    const raw = readFileSync(absPath, "utf8");
    const trailingNewline = raw.endsWith("\n") ? "\n" : "";
    const parsed = JSON.parse(raw);
    mutate(parsed);
    writeFileSync(absPath, `${JSON.stringify(parsed, null, 2)}${trailingNewline}`, "utf8");
    updated.push(relPath);
  };

  updateJson("package.json", (pkg) => {
    pkg.version = nextVersion;
  });

  updateJson("package-lock.json", (lock) => {
    lock.version = nextVersion;
    if (lock.packages && lock.packages[""]) {
      lock.packages[""].version = nextVersion;
    }
  });

  updateJson("src-tauri/tauri.conf.json", (conf) => {
    conf.version = nextVersion;
  });

  const cargoTomlPath = join(rootDir, "src-tauri/Cargo.toml");
  if (existsSync(cargoTomlPath)) {
    const nextToml = updateCargoTomlVersion(readFileSync(cargoTomlPath, "utf8"), nextVersion);
    writeFileSync(cargoTomlPath, nextToml, "utf8");
    updated.push("src-tauri/Cargo.toml");
  }

  const cargoLockPath = join(rootDir, "src-tauri/Cargo.lock");
  if (existsSync(cargoLockPath)) {
    const nextLock = updateCargoLockVersion(readFileSync(cargoLockPath, "utf8"), nextVersion);
    writeFileSync(cargoLockPath, nextLock, "utf8");
    updated.push("src-tauri/Cargo.lock");
  }

  const appleProjectPath = join(rootDir, "src-tauri/gen/apple/project.yml");
  if (existsSync(appleProjectPath)) {
    const raw = readFileSync(appleProjectPath, "utf8");
    const nextYml = updateAppleProjectVersion(raw, nextVersion);
    if (nextYml !== raw) {
      writeFileSync(appleProjectPath, nextYml, "utf8");
      updated.push("src-tauri/gen/apple/project.yml");
    }
  }

  return updated;
}

function git(args, { stdio = "pipe", allowFailure = false } = {}) {
  const result = spawnSync("git", args, {
    encoding: "utf8",
    stdio,
  });
  if (result.error) throw result.error;
  if (result.status !== 0 && !allowFailure) {
    const detail = (result.stderr || result.stdout || "").trim();
    throw new Error(`git ${args.join(" ")} failed${detail ? `: ${detail}` : ""}`);
  }
  return result;
}

function gitRefExists(ref) {
  return git(["show-ref", "--verify", "--quiet", ref], { allowFailure: true }).status === 0;
}

export async function promptVersion(rl, currentVersion) {
  while (true) {
    const answer = await rl.question(`New version (current: ${currentVersion}): `);
    const normalized = normalizeVersionInput(answer);
    if (!parseSemver(normalized)) {
      console.log("Please enter a valid semantic version (for example: 0.2.0 or 0.2.0-beta.1).");
      continue;
    }
    const comparison = compareSemver(normalized, currentVersion);
    if (comparison <= 0) {
      const relation = comparison === 0 ? "the same as" : "lower than";
      console.warn(
        `Warning: ${normalized} is ${relation} the current version ${currentVersion}. ` +
          "Existing installs will not auto-update unless the release version is strictly higher.",
      );
      const confirm = await rl.question(`Use version ${normalized} anyway? [y/N] `);
      if (!/^(y|yes)$/i.test(confirm.trim())) {
        continue;
      }
    }
    return normalized;
  }
}

export function editDescription(spawn = spawnSync) {
  const dir = mkdtempSync(join(tmpdir(), "pax-release-"));
  const file = join(dir, "release.md");
  try {
    writeFileSync(file, "");
    const { error, status } = spawn("vim", [
      "-n", "-i", "NONE", "--cmd", "set encoding=utf-8",
      "-c", "set paste showmode", "-c", "startinsert", file,
    ], { stdio: "inherit" });
    if (error?.code === "ENOENT") throw new Error("Install Vim and make sure vim is on PATH.");
    if (error) throw error;
    if (status !== 0) throw new Error("Release cancelled. Vim exited without confirming the description.");

    const description = readFileSync(file, "utf8").replace(/\r\n/g, "\n").trimEnd();
    if (!description) throw new Error("Release cancelled. A release description is required.");
    return description;
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

async function main() {
  const rootDir = resolve(".");
  const tauriConfPath = join(rootDir, "src-tauri/tauri.conf.json");
  const tauriConf = JSON.parse(readFileSync(tauriConfPath, "utf8"));
  const currentVersion = tauriConf.version;

  if (!parseSemver(currentVersion)) {
    throw new Error(`Current version "${currentVersion}" in src-tauri/tauri.conf.json is not valid semver.`);
  }

  const sourceBranch = execFileSync("git", ["symbolic-ref", "--short", "HEAD"], {
    encoding: "utf8",
  }).trim();

  if (sourceBranch === "release") {
    throw new Error('You are currently on the "release" branch. Switch back to your main development branch first.');
  }

  const dirtyTracked = git(["status", "--porcelain", "--untracked-files=no"]).stdout.trim();
  if (dirtyTracked) {
    throw new Error(
      "You have uncommitted changes to tracked files. Commit or stash them before running npm run release:\n" +
        dirtyTracked,
    );
  }

  if (!process.stdin.isTTY || !process.stdout.isTTY) {
    throw new Error("npm run release must be run in an interactive terminal.");
  }

  const rl = createInterface({
    input: process.stdin,
    output: process.stdout,
    terminal: process.platform === "win32" ? false : undefined,
  });
  let nextVersion;
  try {
    if (tauriConf.plugins?.updater?.pubkey === PLACEHOLDER_PUBKEY) {
      console.log(
        "Warning: plugins.updater.pubkey in src-tauri/tauri.conf.json is still the placeholder value.",
      );
      console.log(
        "Paste your public key from `npx tauri signer generate` into src-tauri/tauri.conf.json before shipping auto-updates.",
      );
      const cont = await rl.question("Continue anyway? [y/N] ");
      if (!/^(y|yes)$/i.test(cont.trim())) {
        console.log("Release cancelled.");
        return;
      }
    }

    nextVersion = await promptVersion(rl, currentVersion);
  } finally {
    rl.close();
  }

  console.log("Write or paste the release description in Vim. Press Esc, then :wq to review or :cq to cancel.");
  const description = editDescription();
  console.log("\nRelease summary:");
  console.log(`  Version:     ${currentVersion} -> ${nextVersion}`);
  console.log(`  Commit:      release v${nextVersion}`);
  console.log(`  From branch: ${sourceBranch}`);
  console.log("  Target:      merge into release and push origin/release");
  console.log("  Description:");
  for (const line of description.split("\n")) {
    console.log(`    ${line}`);
  }

  const review = createInterface({ input: process.stdin, output: process.stdout });
  try {
    const confirm = await review.question("\nProceed? [y/N] ");
    if (!/^(y|yes)$/i.test(confirm.trim())) {
      console.log("Release cancelled.");
      return;
    }
  } finally {
    review.close();
  }

  const updatedFiles = updateVersionFiles(rootDir, nextVersion);
  console.log(`\nUpdated version to ${nextVersion} in: ${updatedFiles.join(", ")}`);

  git(["add", "--", ...updatedFiles], { stdio: "inherit" });
  const hasStagedChanges =
    git(["diff", "--cached", "--quiet"], { allowFailure: true }).status !== 0;
  const commitArgs = ["commit"];
  if (!hasStagedChanges) commitArgs.push("--allow-empty");
  commitArgs.push("-m", `release v${nextVersion}`, "-m", description);
  git(commitArgs, { stdio: "inherit" });

  // Fetch origin/release if it already exists on the remote.
  git(["fetch", "origin", "release"], { allowFailure: true, stdio: "inherit" });

  const hasLocalRelease = gitRefExists("refs/heads/release");
  const hasRemoteRelease = gitRefExists("refs/remotes/origin/release");

  let switchedToRelease = false;
  try {
    if (hasLocalRelease) {
      git(["checkout", "release"], { stdio: "inherit" });
      switchedToRelease = true;
      if (hasRemoteRelease) {
        git(["merge", "--ff-only", "origin/release"], { stdio: "inherit" });
      }
      git(["merge", "--no-edit", sourceBranch], { stdio: "inherit" });
    } else if (hasRemoteRelease) {
      git(["checkout", "-b", "release", "origin/release"], { stdio: "inherit" });
      switchedToRelease = true;
      git(["merge", "--no-edit", sourceBranch], { stdio: "inherit" });
    } else {
      git(["checkout", "-b", "release"], { stdio: "inherit" });
      switchedToRelease = true;
    }

    git(["push", "-u", "origin", "release"], { stdio: "inherit" });
  } finally {
    if (switchedToRelease) {
      const hasMergeHead = git(["rev-parse", "-q", "--verify", "MERGE_HEAD"], {
        allowFailure: true,
      }).status === 0;
      if (!hasMergeHead) {
        git(["checkout", sourceBranch], { stdio: "inherit", allowFailure: true });
      }
    }
  }

  console.log(`\nPushed release v${nextVersion} to origin/release.`);
  console.log(`Switched back to ${sourceBranch} (push ${sourceBranch} when ready to sync the version bump commit).`);
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  main().catch((err) => {
    console.error(`\nRelease failed: ${err.message}`);
    process.exit(1);
  });
}
