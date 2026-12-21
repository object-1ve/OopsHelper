#!/usr/bin/env node
/**
 * release-body.mjs — generate the GitHub Release body from git history.
 *
 * Usage: node .github/scripts/release-body.mjs <tag> [outputFile]
 *   <tag>        version tag, e.g. v0.1.1 (also accepts without the v prefix)
 *   outputFile   optional; defaults to stdout
 *
 * Range: previous reachable version tag (exclusive) .. current tag (inclusive).
 * If the tag does not exist yet (manual workflow_dispatch), HEAD is used.
 */

import { execSync } from "node:child_process";
import { writeFileSync } from "node:fs";

function tryExec(cmd) {
  try {
    return execSync(cmd, { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] });
  } catch {
    return null;
  }
}

function previousTag(tag) {
  const out = tryExec(`git describe --tags --abbrev=0 ${tag}~1`);
  return out ? out.trim() : null;
}

function main() {
  const args = process.argv.slice(2);
  if (args.length < 1 || args.length > 2) {
    console.error("用法: node .github/scripts/release-body.mjs <tag> [outputFile]");
    process.exit(2);
  }
  const rawTag = args[0];
  const outFile = args[1];
  const version = rawTag.replace(/^v/, "");

  const tagExists = tryExec(`git rev-parse --verify --quiet ${rawTag}^{commit}`) !== null;
  let range;
  if (tagExists) {
    const prev = previousTag(rawTag);
    range = prev ? `${prev}..${rawTag}` : rawTag;
  } else {
    range = "HEAD";
  }

  const log = tryExec(`git log --no-merges --format=%h%x09%s --no-decorate ${range}`);
  if (log === null) {
    console.error(`无法从 git 获取提交记录（范围: ${range}）。`);
    process.exit(1);
  }
  const lines = log.trim().split("\n").filter(Boolean);

  const body = [
    `## ${version}`,
    ``,
    lines.length > 0 ? `本次发布共 ${lines.length} 次提交:` : `(该版本无新的提交)`,
    ``,
    ...lines.map((l) => `- ${l}`),
    ``,
  ].join("\n");

  if (outFile) {
    writeFileSync(outFile, body);
    console.log(`已写入 ${outFile}`);
  } else {
    process.stdout.write(body);
  }
}

main();
