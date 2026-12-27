#!/usr/bin/env node

import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, "..");
const DESKTOP_CARGO_TOML = path.join(REPO_ROOT, "desktop", "Cargo.toml");
const DESKTOP_CARGO_LOCK = path.join(REPO_ROOT, "desktop", "Cargo.lock");
const DIST_DIR = path.join(REPO_ROOT, "dist", "Tuka");
const RELEASE_DIR = path.join(REPO_ROOT, "dist", "release");

function windowsReleaseTag(version) {
  return `v${version}+windows`;
}

let onFailCleanup = null;

function fail(message) {
  if (onFailCleanup) {
    const fn = onFailCleanup;
    onFailCleanup = null;
    try {
      fn();
    } catch {
      // Best-effort cleanup on failure.
    }
  }
  console.error(`[release-windows] ${message}`);
  process.exit(1);
}

function log(message) {
  console.log(`[release-windows] ${message}`);
}

function printHelp() {
  console.log(`
Usage:
  npm run release:windows -- [options]
  node scripts/release-windows.mjs [options]

Behavior:
  - Uses the shared SemVer in desktop/Cargo.toml, the same source as macOS and Android.
  - Without --bump/--version, publishes v<current>+windows when that tag is absent.
    Ship platforms at different times without giving them different numbers.
  - --bump or --version updates desktop/Cargo.toml and desktop/Cargo.lock, then tags.
    Release the other platforms at the current number first if that number should ship there.
  - Builds the portable bundle on this Windows machine (no GitHub Actions).
  - Compiles an Inno Setup installer, dist/release/Tuka-Setup-<version>-windows-<arch>.exe,
    plus SHA256SUMS.txt. Requires ISCC.exe from Inno Setup 6.
  - Pushes the commit/tag and publishes a GitHub Release with gh.
    The release is not marked latest, so it does not replace the Android release.

Options:
  --bump <type>      Bump semver before tagging (patch | minor | major)
  --version <ver>    Explicit version to release (e.g. 0.1.0 or 0.1.1-beta.1)
  --remote <name>    Git remote name (default: origin)
  --allow-dirty      Allow a dirty working tree (not recommended)
  --skip-build       Reuse an existing dist/Tuka bundle
  --skip-release     Skip gh release create (still tags and pushes unless --no-push)
  --no-push          Create commit/tag locally without pushing or publishing
  --dry-run          Print planned actions without writing files or running mutations
  -h, --help         Show this help
`);
}

function parseArgs(argv) {
  const args = {
    bump: null,
    version: null,
    remote: "origin",
    allowDirty: false,
    skipBuild: false,
    skipRelease: false,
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
    if (arg === "--skip-build") {
      args.skipBuild = true;
      continue;
    }
    if (arg === "--skip-release") {
      args.skipRelease = true;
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
        .replace(/^Windows-v/i, "")
        .replace(/^windows-v/i, "")
        .replace(/^v/, "")
        .replace(/\+windows$/i, "");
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

function ensureCommand(command) {
  const checker = process.platform === "win32" ? "where.exe" : "which";
  const result = run(checker, [command], { capture: true, allowFailure: true });
  if (result.status !== 0) {
    fail(`Required command not found: ${command}`);
  }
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
    fail(`Current Windows version is not valid semver: ${current}`);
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

function windowsArch() {
  if (process.arch === "x64") return "x64";
  if (process.arch === "arm64") return "arm64";
  fail(`Unsupported Windows architecture: ${process.arch}`);
  return "";
}

function listDirtyPaths() {
  const result = run("git", ["status", "--porcelain"], { capture: true });
  return (result.stdout || "")
    .split(/\r?\n/)
    .map((line) => line.trimEnd())
    .filter(Boolean)
    .map((line) => {
      let pathPart = line.slice(3);
      if (pathPart.includes(" -> ")) {
        pathPart = pathPart.split(" -> ").pop();
      }
      return pathPart.replace(/\\/g, "/");
    });
}

function ensureCleanGit(allowDirty) {
  const dirty = listDirtyPaths();
  if (dirty.length && !allowDirty) {
    fail(
      `Git working tree is not clean. Commit or stash changes first, or pass --allow-dirty.\n${dirty.join("\n")}`,
    );
  }
}

function ensureGhAuth() {
  const result = run("gh", ["auth", "status"], { capture: true, allowFailure: true });
  if (result.status !== 0) {
    const detail = `${result.stderr || ""}\n${result.stdout || ""}`.trim();
    fail(`GitHub CLI is not authenticated. Run \`gh auth login\` first.${detail ? `\n${detail}` : ""}`);
  }
}

function fetchWindowsTags(remote) {
  run("git", ["fetch", remote, "refs/tags/Windows-v*:refs/tags/Windows-v*"], {
    allowFailure: true,
  });
  run("git", ["fetch", remote, "refs/tags/v*:refs/tags/v*"], { allowFailure: true });
}

function tagExistsLocally(tagName) {
  const res = run("git", ["rev-parse", "-q", "--verify", `refs/tags/${tagName}`], {
    capture: true,
    allowFailure: true,
  });
  return res.status === 0;
}

function previousWindowsTag(tagName) {
  const result = run(
    "git",
    ["tag", "--list", "v*+windows", "Windows-v*", "--sort=-version:refname"],
    {
      capture: true,
    },
  );
  return (
    (result.stdout || "")
      .split(/\r?\n/)
      .map((line) => line.trim())
      .find((line) => line && line !== tagName) || ""
  );
}

function sha256File(filePath) {
  const hash = crypto.createHash("sha256");
  hash.update(fs.readFileSync(filePath));
  return hash.digest("hex");
}

function buildBundle(version) {
  log(`Building Windows bundle ${version}...`);
  // pwsh, not Windows PowerShell 5.1: when 5.1 is spawned from pwsh with
  // redirected stdio it keeps the parent PSModulePath and cannot see Get-FileHash.
  run("pwsh.exe", [
    "-NoProfile",
    "-ExecutionPolicy",
    "Bypass",
    "-File",
    path.join(REPO_ROOT, "scripts", "bundle-windows.ps1"),
    "-Version",
    version,
  ]);
  const exePath = path.join(DIST_DIR, "tuka.exe");
  if (!fs.existsSync(exePath)) {
    fail(`Bundle finished but ${exePath} is missing`);
  }
  const versionFile = path.join(DIST_DIR, "version.txt");
  if (!fs.existsSync(versionFile)) {
    fail(`Bundle finished but ${versionFile} is missing`);
  }
  const stamped = fs.readFileSync(versionFile, "utf8").replace(/^\uFEFF/, "").trim();
  if (stamped !== version) {
    fail(`Bundle version.txt is ${stamped || "<empty>"}, expected ${version}`);
  }
}

function resolveIscc() {
  const candidates = [];
  const where = run("where.exe", ["ISCC.exe"], { capture: true, allowFailure: true });
  if (where.status === 0) {
    for (const line of (where.stdout || "").split(/\r?\n/)) {
      const found = line.trim();
      if (found) candidates.push(found);
    }
  }
  const roots = [
    process.env.LOCALAPPDATA && path.join(process.env.LOCALAPPDATA, "Programs"),
    process.env["ProgramFiles(x86)"],
    process.env.ProgramFiles,
  ];
  for (const root of roots) {
    if (root) candidates.push(path.join(root, "Inno Setup 6", "ISCC.exe"));
  }
  const iscc = candidates.find((candidate) => fs.existsSync(candidate));
  if (!iscc) {
    fail("Inno Setup 6 compiler (ISCC.exe) was not found. Install it from https://jrsoftware.org/isdl.php");
  }
  return iscc;
}

function innoArch(arch) {
  if (arch === "arm64") return { allowed: "arm64", mode: "arm64" };
  return { allowed: "x64compatible", mode: "x64compatible" };
}

function packageRelease(version, arch) {
  const parsed = parseSemver(version);
  const setupName = `Tuka-Setup-${version}-windows-${arch}.exe`;
  const setupPath = path.join(RELEASE_DIR, setupName);
  const sumsPath = path.join(RELEASE_DIR, "SHA256SUMS.txt");
  const inno = innoArch(arch);
  fs.mkdirSync(RELEASE_DIR, { recursive: true });
  if (fs.existsSync(setupPath)) fs.rmSync(setupPath, { force: true });
  log(`Compiling ${setupName}...`);
  run(resolveIscc(), [
    `/DAppVersion=${version}`,
    `/DVersionInfoVersion=${parsed.major}.${parsed.minor}.${parsed.patch}.0`,
    `/DSourceDir=${DIST_DIR.replace(/\\/g, "/")}`,
    `/DOutputDir=${RELEASE_DIR.replace(/\\/g, "/")}`,
    `/DArch=${arch}`,
    `/DArchAllowed=${inno.allowed}`,
    `/DArchMode=${inno.mode}`,
    path.join(REPO_ROOT, "scripts", "inno", "tuka.iss"),
  ]);
  if (!fs.existsSync(setupPath)) {
    fail(`Expected setup was not created: ${setupPath}`);
  }
  const digest = sha256File(setupPath);
  fs.writeFileSync(sumsPath, `${digest}  ${setupName}\n`, "utf8");
  log(`SHA-256 ${digest}  ${setupName}`);
  return { setupName, setupPath, sumsPath, digest };
}

function commitSubject(tagName) {
  const subject = `chore(windows): release ${tagName}`;
  if (subject.length > 72) {
    fail(`Commit subject exceeds 72 characters (${subject.length}): ${subject}`);
  }
  return subject;
}

function buildReleaseNotes({ version, arch, setupName, digest, tagName, previousTag }) {
  const lines = [
    `## Tuka Desktop for Windows (v${version})`,
    "",
    `### 安装包（Windows \`${arch}\`）`,
    `- \`${setupName}\`：双击安装。默认安装到 \`%LOCALAPPDATA%\\Programs\\Tuka\`（当前用户，不需要管理员），并创建开始菜单快捷方式。可在 Windows「应用」中卸载。`,
    "",
    "### SHA-256 校验",
    "```text",
    `${digest}  ${setupName}`,
    "```",
  ];

  if (previousTag) {
    const repo = run("gh", ["repo", "view", "--json", "nameWithOwner", "-q", ".nameWithOwner"], {
      capture: true,
    }).stdout.trim();
    const notes = run(
      "gh",
      [
        "api",
        `repos/${repo}/releases/generate-notes`,
        "-f",
        `tag_name=${tagName}`,
        "-f",
        `previous_tag_name=${previousTag}`,
        "--jq",
        ".body",
      ],
      { capture: true, allowFailure: true },
    );
    const body = (notes.stdout || "").trim();
    if (notes.status === 0 && body) {
      lines.push("", "---", "", body);
    } else {
      log("Skipped auto-generated notes (GitHub generate-notes failed).");
    }
  }

  const notesPath = path.join(os.tmpdir(), `tuka-windows-release-notes-${process.pid}.md`);
  fs.writeFileSync(notesPath, `${lines.join("\n")}\n`, "utf8");
  return notesPath;
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  if (process.platform !== "win32") {
    fail("Windows releases are built and published manually on Windows, not via GitHub Actions.");
  }

  ensureCommand("git");
  ensureCommand("pwsh.exe");
  if (!args.skipRelease && !args.noPush) {
    ensureCommand("gh");
  }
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

  const tagName = windowsReleaseTag(nextVersion);
  const arch = windowsArch();
  const setupName = `Tuka-Setup-${nextVersion}-windows-${arch}.exe`;
  const versionChanged = nextVersion !== currentVersion;
  const publish = !args.skipRelease && !args.noPush;

  log(`Current desktop version: ${currentVersion}`);
  log(`Target Windows release version: ${nextVersion}`);
  log(`Git tag: ${tagName}`);
  log(`Artifact: dist/release/${setupName}`);
  log(`Update Cargo.toml/Cargo.lock: ${versionChanged ? "yes" : "no (already matches)"}`);
  if (
    versionChanged &&
    !tagExistsLocally(`v${currentVersion}+macos`) &&
    !tagExistsLocally(`macos-v${currentVersion}`)
  ) {
    log(
      `Warning: macOS tag for ${currentVersion} does not exist. Bumping skips a macOS release at ${currentVersion}. Run npm run release:macos without --bump first if that version should ship.`,
    );
  }
  log(`Build bundle: ${args.skipBuild ? "no (--skip-build)" : "yes"}`);
  log(`Push to ${args.remote}: ${args.noPush ? "no (--no-push)" : "yes"}`);
  log(`GitHub Release: ${publish ? "yes (manual gh release create, not GitHub Actions)" : "no"}`);

  log(`Inno Setup: ${resolveIscc()}`);
  if (args.dryRun) {
    log("Dry-run mode enabled. No files modified and no build, commit, tag, or push executed.");
    return;
  }

  if (!args.noPush) {
    fetchWindowsTags(args.remote);
  }
  if (tagExistsLocally(tagName)) {
    fail(`Local tag already exists: ${tagName}. Use --bump patch|minor|major or --version <X.Y.Z>.`);
  }
  if (publish) {
    ensureGhAuth();
  }

  const filesToStage = [];
  if (versionChanged) {
    const hasCargoLock = fs.existsSync(DESKTOP_CARGO_LOCK);
    const origCargoLockText = hasCargoLock ? fs.readFileSync(DESKTOP_CARGO_LOCK, "utf8") : null;
    const nextCargoToml = replaceDesktopCargoVersion(cargoTomlText, nextVersion);
    fs.writeFileSync(DESKTOP_CARGO_TOML, nextCargoToml, "utf8");
    filesToStage.push("desktop/Cargo.toml");
    if (hasCargoLock) {
      const nextCargoLock = replaceDesktopCargoLockVersion(origCargoLockText, nextVersion);
      fs.writeFileSync(DESKTOP_CARGO_LOCK, nextCargoLock, "utf8");
      filesToStage.push("desktop/Cargo.lock");
    }
    onFailCleanup = () => {
      fs.writeFileSync(DESKTOP_CARGO_TOML, cargoTomlText, "utf8");
      if (hasCargoLock && origCargoLockText !== null) {
        fs.writeFileSync(DESKTOP_CARGO_LOCK, origCargoLockText, "utf8");
      }
      log("Restored desktop/Cargo.toml and desktop/Cargo.lock after failure.");
    };
    log(`Updated desktop/Cargo.toml${hasCargoLock ? " and desktop/Cargo.lock" : ""} to ${nextVersion} before build`);
  }

  if (args.skipBuild) {
    const exePath = path.join(DIST_DIR, "tuka.exe");
    if (!fs.existsSync(exePath)) {
      fail(`--skip-build requires an existing bundle at ${exePath}`);
    }
    run("python", [path.join(REPO_ROOT, "scripts", "bundle-msvc-runtime.py"), DIST_DIR]);
    fs.writeFileSync(path.join(DIST_DIR, "version.txt"), `${nextVersion}\n`, "utf8");
    log(`Reusing existing bundle and stamped version.txt ${nextVersion}`);
  } else {
    buildBundle(nextVersion);
  }

  if (!args.allowDirty) {
    const expectedDirty = new Set(filesToStage);
    const dirty = listDirtyPaths().filter((p) => !expectedDirty.has(p));
    if (dirty.length) {
      fail(
        `Build produced unexpected working tree changes. Commit or stash them before releasing.\n${dirty.join("\n")}`,
      );
    }
  }

  const packaged = packageRelease(nextVersion, arch);

  if (versionChanged) {
    run("git", ["add", "--", ...filesToStage]);
    run("git", ["commit", "-m", commitSubject(tagName)]);
    onFailCleanup = null;
    log(`Committed shared desktop version update for ${tagName}`);
  }

  run("git", ["tag", "-a", tagName, "-m", `Release Tuka Windows v${nextVersion}`]);
  log(`Created annotated tag ${tagName}`);

  if (args.noPush) {
    log("Skipped pushing and publishing (--no-push).");
    log(`  git push ${args.remote} HEAD && git push ${args.remote} ${tagName}`);
    log(`  gh release create ${tagName} ${packaged.setupPath} ${packaged.sumsPath} --latest=false`);
    return;
  }

  if (versionChanged) {
    run("git", ["push", args.remote, "HEAD"]);
  }
  run("git", ["push", args.remote, tagName]);
  log(`Pushed ${tagName} to ${args.remote}`);

  if (args.skipRelease) {
    log("Skipped GitHub Release (--skip-release).");
    return;
  }

  const previousTag = previousWindowsTag(tagName);
  const notesPath = buildReleaseNotes({
    version: nextVersion,
    arch,
    setupName: packaged.setupName,
    digest: packaged.digest,
    tagName,
    previousTag,
  });
  try {
    const ghArgs = [
      "release",
      "create",
      tagName,
      packaged.setupPath,
      packaged.sumsPath,
      "--title",
      `Tuka Windows v${nextVersion}`,
      "--notes-file",
      notesPath,
      "--latest=false",
    ];
    if (parseSemver(nextVersion)?.prerelease) {
      ghArgs.push("--prerelease");
    }
    run("gh", ghArgs);
  } finally {
    fs.rmSync(notesPath, { force: true });
  }
  log(`Published GitHub Release ${tagName} without using GitHub Actions.`);
}

main();
