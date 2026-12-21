#!/usr/bin/env node
/**
 * release-body.mjs — generate the GitHub Release body from git history.
 *
 * Usage: node .github/scripts/release-body.mjs <tag> [outputFile] [--notes]
 *   <tag>        version tag, e.g. v0.1.2 (also accepts without the v prefix)
 *   outputFile   optional; defaults to stdout
 *   --notes      emit compact plain-text notes for latest.json instead of the
 *                full Markdown release body (no download table / commit links)
 *
 * Range: previous reachable version tag (exclusive) .. current tag (inclusive).
 * If the tag does not exist yet (manual workflow_dispatch), HEAD is used.
 *
 * Commits are grouped by their `[ADD]` / `[IMP]` / `[REF]` / `[REM]` / `[FIX]`
 * prefix (the OopsHelper commit convention), matching the release layout of
 * DEEIX-AI/Winc: categorized sections followed by a download table.
 */

import { execSync } from "node:child_process";
import { writeFileSync } from "node:fs";

const DEFAULT_REPO = "object-1ve/OopsHelper";

// Section order mirrors Winc's release notes: features, improvements, fixes,
// with the remaining OopsHelper commit types in between.
const SECTIONS = [
  { type: "ADD", heading: "✨ 新功能" },
  { type: "IMP", heading: "⚡ 优化" },
  { type: "REF", heading: "♻️ 重构" },
  { type: "REM", heading: "🗑️ 移除" },
  { type: "FIX", heading: "🐛 修复" },
  { type: "OTHER", heading: "📦 其他" },
];

function tryExec(cmd) {
  try {
    return execSync(cmd, { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] });
  } catch {
    return null;
  }
}

function normalizeTag(raw) {
  return raw.startsWith("v") ? raw : `v${raw}`;
}

function previousTag(tag) {
  const out = tryExec(`git describe --tags --abbrev=0 ${tag}~1`);
  return out ? out.trim() : null;
}

function parseCommits(log) {
  const items = [];
  for (const line of log.split(/\r?\n/)) {
    if (!line.trim()) continue;
    const tab = line.indexOf("\t");
    if (tab < 0) continue;
    const hash = line.slice(0, tab).trim();
    const subject = line.slice(tab + 1).trim();
    const match = subject.match(/^\[(ADD|IMP|REF|REM|FIX)\]\s*(.*)$/i);
    const type = match ? match[1].toUpperCase() : "OTHER";
    const text = match ? match[2].trim() || subject : subject;
    items.push({ hash, short: hash.slice(0, 7), text, type });
  }
  return items;
}

function grouped(items) {
  return SECTIONS.map((section) => ({
    ...section,
    entries: items.filter((item) => item.type === section.type),
  })).filter((section) => section.entries.length > 0);
}

function buildReleaseBody(version, items, repo) {
  const parts = [];
  for (const section of grouped(items)) {
    parts.push(`### ${section.heading}`, "");
    for (const item of section.entries) {
      const commitUrl = `https://github.com/${repo}/commit/${item.hash}`;
      parts.push(`- ${item.text}（[${item.short}](${commitUrl})）`);
    }
    parts.push("");
  }
  if (items.length === 0) {
    parts.push("该版本没有新的提交。", "");
  }
  parts.push(
    "### ⏬ 下载",
    "",
    "| 平台 | 下载 |",
    "| --- | --- |",
    `| Windows · x86_64 | \`OopsHelper-${version}-windows-x64.exe\` |`,
    `| Windows · x86_64 · 便携版 | \`OopsHelper-${version}-windows-x64.zip\` |`,
    "",
    "校验值见 `SHA256SUMS.txt`，`latest.json` 为应用内更新清单。",
    "",
  );
  return parts.join("\n");
}

function buildUpdaterNotes(items) {
  const parts = [];
  for (const section of grouped(items)) {
    parts.push(section.heading);
    for (const item of section.entries) {
      parts.push(`- ${item.text}`);
    }
    parts.push("");
  }
  if (items.length === 0) {
    parts.push("该版本没有新的提交。");
  }
  return `${parts.join("\n").trimEnd()}\n`;
}

function main() {
  const args = process.argv.slice(2);
  const notes = args.includes("--notes");
  const positional = args.filter((arg) => arg !== "--notes");
  if (positional.length < 1 || positional.length > 2) {
    console.error("用法: node .github/scripts/release-body.mjs <tag> [outputFile] [--notes]");
    process.exit(2);
  }
  const tag = normalizeTag(positional[0]);
  const outFile = positional[1];
  const version = tag.replace(/^v/, "");

  // `^{commit}` is mangled by cmd.exe on Windows runners, so check the tag ref
  // directly; otherwise the range silently falls back to the whole history.
  const tagExists = tryExec(`git rev-parse --verify --quiet refs/tags/${tag}`) !== null;
  let range;
  if (tagExists) {
    const prev = previousTag(tag);
    range = prev ? `${prev}..${tag}` : tag;
  } else {
    range = "HEAD";
  }

  const log = tryExec(`git log --no-merges --format=%H%x09%s --no-decorate ${range}`);
  if (log === null) {
    console.error(`无法从 git 获取提交记录（范围: ${range}）。`);
    process.exit(1);
  }
  const items = parseCommits(log);
  const body = notes
    ? buildUpdaterNotes(items)
    : buildReleaseBody(version, items, process.env.GITHUB_REPOSITORY || DEFAULT_REPO);

  if (outFile) {
    writeFileSync(outFile, body);
    console.log(`已写入 ${outFile}`);
  } else {
    process.stdout.write(body);
  }
}

main();
