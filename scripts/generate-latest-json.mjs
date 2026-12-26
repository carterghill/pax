import { existsSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

function requireArtifact(dir, file) {
  const stat = statSync(join(dir, file), { throwIfNoEntry: false });
  if (!stat?.isFile() || !stat.size) throw new Error(`Missing or empty release artifact: ${file}`);
}

export function buildLatestManifest({
  version,
  notes,
  pubDate = new Date().toISOString(),
  repo,
  tag,
  artifactsDir,
  requireDesktopAssets = false,
}) {
  if (!version) throw new Error("Missing required --version");
  if (!repo) throw new Error("Missing required --repo");
  if (!tag) throw new Error("Missing required --tag");
  if (!artifactsDir) throw new Error("Missing required --artifacts-dir");

  const entries = readdirSync(artifactsDir)
    .filter((name) => /^updater-.+\.json$/.test(name))
    .sort();

  if (entries.length === 0) {
    throw new Error(`No updater-*.json metadata files found in ${artifactsDir}`);
  }

  const platforms = {};
  const expected = new Map();
  if (requireDesktopAssets) {
    for (const [arch, label, linux] of [["x86_64", "x64", "amd64"], ["aarch64", "arm64", "aarch64"]]) {
      requireArtifact(artifactsDir, `pax_${version}_${arch}.dmg`);
      expected.set(`darwin-${arch}`, `pax_${version}_${arch}.app.tar.gz`);
      expected.set(`linux-${arch}`, `pax_${version}_${linux}.AppImage`);
      expected.set(`windows-${arch}`, `pax_${version}_${label}-setup.exe`);
    }
  }
  for (const metaFile of entries) {
    const meta = JSON.parse(
      readFileSync(join(artifactsDir, metaFile), "utf8").replace(/^\uFEFF/, ""),
    );
    const { target, file, sigFile } = meta;
    if (!target || !file || !sigFile) {
      throw new Error(`Invalid updater metadata in ${metaFile}: expected target, file, and sigFile`);
    }

    if (requireDesktopAssets) {
      if (expected.get(target) !== file || sigFile !== `${file}.sig`) {
        throw new Error(`Unexpected release files for ${target}: ${file}, ${sigFile}`);
      }
      expected.delete(target);
    }
    requireArtifact(artifactsDir, file);

    const sigPath = join(artifactsDir, sigFile);
    if (!existsSync(sigPath)) {
      throw new Error(`Updater signature missing for ${target}: ${sigFile}`);
    }

    const signature = readFileSync(sigPath, "utf8").replace(/^\uFEFF/, "").trim();
    if (!signature) {
      throw new Error(`Updater signature file is empty for ${target}: ${sigFile}`);
    }

    platforms[target] = {
      signature,
      url: `https://github.com/${repo}/releases/download/${tag}/${encodeURIComponent(file)}`,
    };
  }

  if (expected.size) throw new Error(`Missing updater targets: ${[...expected.keys()].join(", ")}`);
  // v0.1.0 NVENC clients request these custom targets. Both channels now
  // install the exact same signed executable for their architecture.
  for (const target of ["windows-x86_64", "windows-aarch64"]) {
    if (platforms[target]) platforms[`${target}-nvenc`] ??= platforms[target];
  }
  return {
    version,
    notes: notes ?? "",
    pub_date: pubDate,
    platforms,
  };
}

function parseArgs(argv) {
  const args = {};
  for (let i = 0; i < argv.length; i++) {
    const key = argv[i];
    if (key === "--require-desktop-assets") {
      args.requireDesktopAssets = true;
      continue;
    }
    if (!key.startsWith("--")) {
      throw new Error(`Unexpected positional argument: ${key}`);
    }
    const val = argv[i + 1];
    if (val === undefined || val.startsWith("--")) {
      throw new Error(`Missing value for ${key}`);
    }
    args[key.slice(2)] = val;
    i++;
  }
  return args;
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  const notes = args["notes-file"]
    ? readFileSync(args["notes-file"], "utf8").trim()
    : (args.notes ?? "");

  const manifest = buildLatestManifest({
    requireDesktopAssets: args.requireDesktopAssets,
    version: args.version,
    notes,
    pubDate: args["pub-date"] || new Date().toISOString(),
    repo: args.repo,
    tag: args.tag,
    artifactsDir: args["artifacts-dir"],
  });

  const outPath = args.out || join(args["artifacts-dir"], "latest.json");
  writeFileSync(outPath, `${JSON.stringify(manifest, null, 2)}\n`, "utf8");
  console.log(
    `Wrote ${outPath} for v${manifest.version} with targets: ${Object.keys(manifest.platforms).join(", ")}`,
  );
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  main();
}
