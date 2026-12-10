#!/usr/bin/env node

import fs from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, "..");
const DESKTOP_CARGO_TOML = path.join(REPO_ROOT, "desktop", "Cargo.toml");
const DESKTOP_CARGO_LOCK = path.join(REPO_ROOT, "desktop", "Cargo.lock");

function macosReleaseTag(version) {
  return `v${version}+macos`;
}

function fail(message) {
  console.error(`[release-macos] ${message}`);
  process.exit(1);
}

function log(message) {
  console.log(`[release-macos] ${message}`);
}

function printHelp() {
  console.log(`
Usage:
  npm run release:macos -- [options]
  node scripts/release-macos.mjs [options]

Behavior:
  - Reads the shared SemVer from desktop/Cargo.toml (also used by Windows and Android).
  - Without --bump/--version, tags v<current>+macos when that tag does not exist, so one platform can catch up later.
  - Creates and pushes git tag "v<version>+macos" to trigger the GitHub Actions macOS release workflow.
  - If --bump or --version changes desktop/Cargo.toml, updates desktop/Cargo.lock and commits before tagging.
    Release Windows/Android at the current number first if that number should ship there too.

Options:
  --bump <type>      Bump semver before tagging (patch | minor | major)
  --version <ver>    Explicit version to release (e.g. 0.1.0 or 0.1.1-beta.1)
  --remote <name>    Git remote name (default: origin)
  --allow-dirty      Allow a dirty working tree (not recommended)
  --no-push          Create commit/tag locally without pushing to remote
  --dry-run          Print planned actions without writing files or running git mutations
  -h, --help         Show this help
`);
}

function parseArgs(argv) {
  const args = {
    bump: null,
    version: null,
    remote: "origin",
    allowDirty: false,
    noPush: false,
    dryRun: false,
  };

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "-h" || arg === "--help") {
      printHelp();
      process.exit(0);
    }
    if (arg === "--allow-dirty") {
      args.allowDirty = true;
      continue;
    }
    if (arg === "--no-push") {
      args.noPush = true;
      continue;
    }
    if (arg === "--dry-run") {
      args.dryRun = true;
      continue;
    }
    if (arg === "--bump") {
      const value = argv[i + 1];
      if (!value) fail("--bump requires patch, minor, or major");
      args.bump = value;
      i += 1;
      continue;
    }
    if (arg === "--version") {
      const value = argv[i + 1];
      if (!value) fail("--version requires a semver value, e.g. 0.1.0");
      args.version = value
        .replace(/^macos-v/i, "")
        .replace(/^v/, "")
        .replace(/\+macos$/i, "");
      i += 1;
      continue;
    }
    if (arg === "--remote") {
      const value = argv[i + 1];
      if (!value) fail("--remote requires a git remote name");
      args.remote = value;
      i += 1;
      continue;
    }
    if (["patch", "minor", "major"].includes(arg) && !args.bump) {
      args.bump = arg;
      continue;
    }
    fail(`Unknown argument: ${arg}`);
  }

  if (args.bump && args.version) {
    fail("Use either --bump or --version, not both");
  }
  if (args.bump && !["patch", "minor", "major"].includes(args.bump)) {
    fail(`Unsupported --bump type: ${args.bump} (allowed: patch | minor | major)`);
  }

  return args;
}

function run(command, args, options = {}) {
  const { cwd = REPO_ROOT, capture = false, allowFailure = false } = options;
  const result = spawnSync(command, args, {
    cwd,
    stdio: capture ? ["inherit", "pipe", "pipe"] : "inherit",
    encoding: "utf8",
  });

  if (result.error) {
    fail(`Failed to execute ${command}: ${result.error.message}`);
  }
  if (result.status !== 0 && !allowFailure) {
    if (capture && result.stderr) {
      console.error(result.stderr.trim());
    }
    fail(`Command exited with code ${result.status}: ${command} ${args.join(" ")}`);
  }
  return result;
}

function parseSemver(version) {
  const match = String(version)
    .trim()
    .match(/^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?$/);
  if (!match) return null;
  return {
    major: Number(match[1]),
    minor: Number(match[2]),
    patch: Number(match[3]),
    prerelease: match[4] || null,
  };
}

function bumpSemver(current, bumpType) {
  const parsed = parseSemver(current);
  if (!parsed) {
    fail(`Current desktop version is not valid semver: ${current}`);
  }
  let { major, minor, patch } = parsed;
  if (bumpType === "major") {
    major += 1;
    minor = 0;
    patch = 0;
  } else if (bumpType === "minor") {
    minor += 1;
    patch = 0;
  } else {
    patch += 1;
  }
  return `${major}.${minor}.${patch}`;
}

function readDesktopCargoVersion(cargoTomlText) {
  const match = cargoTomlText.match(
    /(\[package\][\s\S]*?^\s*version\s*=\s*")([^"]+)(")/m,
  );
  if (!match) {
    fail(`Could not find [package] version in ${DESKTOP_CARGO_TOML}`);
  }
  return match[2];
}

function replaceDesktopCargoVersion(cargoTomlText, nextVersion) {
  let replaced = false;
  const updated = cargoTomlText.replace(
    /(\[package\][\s\S]*?^\s*version\s*=\s*")([^"]+)(")/m,
    (_, prefix, _old, suffix) => {
      replaced = true;
      return `${prefix}${nextVersion}${suffix}`;
    },
  );
  if (!replaced) {
    fail(`Failed to update [package] version in ${DESKTOP_CARGO_TOML}`);
  }
  return updated;
}

function replaceDesktopCargoLockVersion(cargoLockText, nextVersion) {
  let replaced = false;
  const updated = cargoLockText.replace(
    /(name\s*=\s*"tuka-desktop"\r?\nversion\s*=\s*")([^"]+)(")/,
    (_, prefix, _old, suffix) => {
      replaced = true;
      return `${prefix}${nextVersion}${suffix}`;
    },
  );
  if (!replaced) {
    fail(`Failed to update tuka-desktop version in ${DESKTOP_CARGO_LOCK}`);
  }
  return updated;
}

function ensureCleanGit(allowDirty) {
  const result = run("git", ["status", "--porcelain"], { capture: true });
  const output = (result.stdout || "").trim();
  if (output && !allowDirty) {
    fail(
      `Git working tree is not clean. Commit or stash changes first, or pass --allow-dirty.\n${output}`,
    );
  }
}

function tagExistsLocally(tagName) {
  const res = run("git", ["rev-parse", "-q", "--verify", `refs/tags/${tagName}`], {
    capture: true,
    allowFailure: true,
  });
  return res.status === 0;
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  ensureCleanGit(args.allowDirty);

  const cargoTomlText = fs.readFileSync(DESKTOP_CARGO_TOML, "utf8");
  const currentVersion = readDesktopCargoVersion(cargoTomlText);
  if (!parseSemver(currentVersion)) {
    fail(`Invalid current version in desktop/Cargo.toml: ${currentVersion}`);
  }

  let nextVersion;
  if (args.version) {
    if (!parseSemver(args.version)) {
      fail(`Invalid --version value: ${args.version}`);
    }
    nextVersion = args.version;
  } else if (args.bump) {
    nextVersion = bumpSemver(currentVersion, args.bump);
  } else {
    nextVersion = currentVersion;
  }

  const tagName = macosReleaseTag(nextVersion);
  if (tagExistsLocally(tagName)) {
    fail(
      `Local tag already exists: ${tagName}. Use --bump patch|minor|major or --version <X.Y.Z>.`,
    );
  }

  const versionChanged = nextVersion !== currentVersion;
  log(`Current desktop version: ${currentVersion}`);
  log(`Target macOS release version: ${nextVersion}`);
  log(`Git tag: ${tagName}`);
  log(`Update Cargo.toml/Cargo.lock: ${versionChanged ? "yes" : "no (already matches)"}`);
  if (
    versionChanged &&
    !tagExistsLocally(`v${currentVersion}+windows`) &&
    !tagExistsLocally(`Windows-v${currentVersion}`)
  ) {
    log(
      `Warning: Windows tag for ${currentVersion} does not exist. Bumping skips a Windows release at ${currentVersion}. Run npm run release:windows without --bump first if that version should ship.`,
    );
  }
  log(`Push to ${args.remote}: ${args.noPush ? "no (--no-push)" : "yes"}`);

  if (args.dryRun) {
    log("Dry-run mode enabled. No files modified or git commands executed.");
    return;
  }

  if (versionChanged) {
    const nextCargoToml = replaceDesktopCargoVersion(cargoTomlText, nextVersion);
    fs.writeFileSync(DESKTOP_CARGO_TOML, nextCargoToml, "utf8");

    const filesToStage = ["desktop/Cargo.toml"];
    if (fs.existsSync(DESKTOP_CARGO_LOCK)) {
      const cargoLockText = fs.readFileSync(DESKTOP_CARGO_LOCK, "utf8");
      const nextCargoLock = replaceDesktopCargoLockVersion(cargoLockText, nextVersion);
      fs.writeFileSync(DESKTOP_CARGO_LOCK, nextCargoLock, "utf8");
      filesToStage.push("desktop/Cargo.lock");
    }

    run("git", ["add", ...filesToStage]);
    run("git", ["commit", "-m", `chore(macos): release ${tagName}`]);
    log(`Committed version update for ${tagName}`);
  }

  run("git", ["tag", "-a", tagName, "-m", `Release Tuka macOS v${nextVersion}`]);
  log(`Created annotated tag ${tagName}`);

  if (args.noPush) {
    log("Skipped pushing (--no-push). Push manually to trigger GitHub Actions:");
    log(`  git push ${args.remote} HEAD && git push ${args.remote} ${tagName}`);
    return;
  }

  if (versionChanged) {
    run("git", ["push", args.remote, "HEAD"]);
  }
  run("git", ["push", args.remote, tagName]);
  log(`Pushed ${tagName} to ${args.remote}. GitHub Actions will build and publish the macOS release.`);
}

main();
