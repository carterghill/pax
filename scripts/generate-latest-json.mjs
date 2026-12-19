import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

export function buildLatestManifest({
  version,
  notes,
  pubDate = new Date().toISOString(),
  repo,
  tag,
  artifactsDir,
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
  for (const metaFile of entries) {
    const meta = JSON.parse(
      readFileSync(join(artifactsDir, metaFile), "utf8").replace(/^\uFEFF/, ""),
    );
    const { target, file, sigFile } = meta;
    if (!target || !file || !sigFile) {
      throw new Error(`Invalid updater metadata in ${metaFile}: expected target, file, and sigFile`);
    }

    const artifactPath = join(artifactsDir, file);
    if (!existsSync(artifactPath)) {
      throw new Error(`Updater artifact missing for ${target}: ${file}`);
    }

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
