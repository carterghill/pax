import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, renameSync, rmSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { prepareCudaHeader } from "./setup-cuda-header.mjs";

if (process.platform !== "win32") throw new Error("Run build:windows on Windows.");

const tauri = fileURLToPath(import.meta.resolve("@tauri-apps/cli/tauri.js"));
const include = await prepareCudaHeader();

const { productName, version } = JSON.parse(readFileSync("src-tauri/tauri.conf.json", "utf8"));
const metadata = execFileSync("cargo", ["metadata", "--format-version", "1", "--no-deps"], {
  cwd: "src-tauri",
  encoding: "utf8",
});
const { target_directory: targetDir } = JSON.parse(metadata);
const output = join("release", "windows");
mkdirSync(output, { recursive: true });
const staging = mkdtempSync(join(output, ".build-"));
const obsolete = [];
try {
  for (const [cpu, label] of [["x86_64", "x64"], ["aarch64", "arm64"]]) {
    const target = `${cpu}-pc-windows-msvc`;
    const prefix = `${productName}_${version}_${label}`;
    console.log(`Building ${label} with automatic NVENC detection`);
    execFileSync(process.execPath, [
      tauri, "build", "--target", target, "--bundles", "nsis",
    ], {
      stdio: "inherit",
      env: { ...process.env, PAX_WINDOWS_NVENC_INCLUDE: include, PAX_UPDATE_TARGET: `windows-${cpu}` },
    });
    const bundle = join(targetDir, target, "release", "bundle", "nsis");
    copyFileSync(join(bundle, `${prefix}-setup.exe`), join(staging, `${prefix}-setup.exe`));
    // Retire outputs of the previous MSI collector and any earlier NVENC run of this version.
    obsolete.push(`${prefix}_en-US.msi`);
    obsolete.push(`${prefix}-nvenc-setup.exe`);
  }
  for (const name of readdirSync(staging)) {
    renameSync(join(staging, name), join(output, name));
  }
  for (const name of obsolete) rmSync(join(output, name), { force: true });
} finally {
  rmSync(staging, { recursive: true, force: true });
}
console.log(`Two Windows setup EXEs are ready in ${output}`);
