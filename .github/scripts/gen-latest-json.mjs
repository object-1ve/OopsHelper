#!/usr/bin/env node
/**
 * gen-latest-json.mjs — build the updater manifest for OopsHelper releases.
 *
 * Usage: node .github/scripts/gen-latest-json.mjs <tag> <distDir> [notesFile]
 *   <tag>        version tag, e.g. v0.1.1
 *   <distDir>    directory containing OopsHelper-<version>-windows-x64.msi (latest.json is written here)
 *   [notesFile]  optional release notes markdown included as `notes`
 *
 * The in-app updater fetches
 *   https://github.com/object-1ve/OopsHelper/releases/latest/download/latest.json
 * downloads the Windows MSI installer listed under assets["windows-x86_64"],
 * verifies its SHA-256 and installs it on restart.
 */
import { createHash } from "node:crypto";
import { existsSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const OWNER = "object-1ve";
const REPO = "OopsHelper";

function main() {
  const [rawTag, distDir = "dist", notesFile] = process.argv.slice(2);
  if (!rawTag) {
    console.error("用法: node .github/scripts/gen-latest-json.mjs <tag> <distDir> [notesFile]");
    process.exit(2);
  }
  const version = rawTag.replace(/^v/, "");
  if (!/^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$/.test(version)) {
    console.error(`非法版本号: "${rawTag}"`);
    process.exit(1);
  }
  const msiName = `OopsHelper-${version}-windows-x64.msi`;
  const msiPath = join(distDir, msiName);
  if (!existsSync(msiPath)) {
    console.error(`缺少更新包: ${msiPath}`);
    process.exit(1);
  }
  const bytes = readFileSync(msiPath);
  const sha256 = createHash("sha256").update(bytes).digest("hex");
  const notes = notesFile && existsSync(notesFile) ? readFileSync(notesFile, "utf8").trim() : "";
  const latest = {
    version,
    tag: rawTag,
    pub_date: new Date().toISOString(),
    notes,
    assets: {
      "windows-x86_64": {
        url: `https://github.com/${OWNER}/${REPO}/releases/download/${rawTag}/${msiName}`,
        sha256,
        size: statSync(msiPath).size,
      },
    },
  };
  const outFile = join(distDir, "latest.json");
  writeFileSync(outFile, JSON.stringify(latest, null, 2) + "\n");
  console.log(`已写入 ${outFile} (v${version}, sha256 ${sha256.slice(0, 12)}…)`);
}

main();
