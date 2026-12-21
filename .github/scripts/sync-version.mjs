#!/usr/bin/env node
// Sync the build version from the git tag (vX.Y.Z) into Cargo.toml so the
// compiled binary reports the released version. No-op without a semver tag
// (manual builds / workflow_dispatch on a branch).

import { readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";

const tag = process.env.GITHUB_REF_NAME ?? "";
const version = tag.replace(/^v/, "");

if (!/^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$/.test(version)) {
  console.log(`No version tag detected (got "${tag}"), skipping version sync.`);
  process.exit(0);
}

const cargoPath = resolve("Cargo.toml");
const cargo = readFileSync(cargoPath, "utf8");
const next = cargo.replace(/^version\s*=\s*"[^"]*"/m, `version = "${version}"`);
if (next === cargo && !cargo.includes(`version = "${version}"`)) {
  console.error("Cargo.toml has no package version field.");
  process.exit(1);
}
writeFileSync(cargoPath, next);
console.log(`  Cargo.toml: version -> ${version}`);
