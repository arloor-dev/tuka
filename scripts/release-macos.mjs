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
const APP_DIR = path.join(REPO_ROOT, "dist", "Tuka.app");
const RELEASE_DIR = path.join(REPO_ROOT, "dist", "release");

function macosReleaseTag(version) {
  return `v${version}+macos`;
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
  - Uses the shared SemVer in desktop/Cargo.toml, the same source as Windows and Android.
  - Without --bump/--version, publishes v<current>+macos when that tag is absent.
    Ship platforms at different times without giving them different numbers.
  - --bump or --version updates desktop/Cargo.toml and desktop/Cargo.lock, then builds and tags.
    Release the other platforms at the current number first if that number should ship there.
  - Builds and signs Tuka.app locally via scripts/bundle-macos.sh (no GitHub Actions),
    producing dist/release/Tuka-v<version>-macos-<arch>.dmg, .zip, and SHA256SUMS.txt.
  - Pushes the commit/tag and publishes a GitHub Release with gh.
    The release is not marked latest, so it does not replace the Android release.

Options:
  --bump <type>          Bump semver before tagging (patch | minor | major)
  --version <ver>        Explicit version to release (e.g. 0.1.0 or 0.1.1-beta.1)
  --build-number <num>   Override CFBundleVersion (default: git commit count)
  --notes <text>         Optional custom Markdown release notes
  --notes-file <path>    Read optional custom Markdown release notes from file
  --remote <name>        Git remote name (default: origin)
  --allow-dirty          Allow a dirty working tree (not recommended)
  --skip-build           Reuse existing dist/release .dmg and .zip for target version
  --skip-release         Skip gh release create (still tags and pushes unless --no-push)
  --no-push              Build, commit, and tag locally without pushing or publishing
  --dry-run              Print planned actions without writing files or running mutations
  -h, --help             Show this help
`);
}

function parseArgs(argv) {
  const args = {
    bump: null,
    version: null,
    buildNumber: null,
    notes: "",
    notesFile: null,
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
        .replace(/^macos-v/i, "")
        .replace(/^v/, "")
        .replace(/\+macos$/i, "");
      i += 1;
      continue;
    }
    if (arg === "--build-number") {
      const value = argv[i + 1];
      if (!value || !/^\d+$/.test(value)) {
        fail("--build-number requires a positive integer");
      }
      args.buildNumber = value;
      i += 1;
      continue;
    }
    if (arg === "--notes") {
      const value = argv[i + 1];
      if (value === undefined) fail("--notes requires a string value");
      args.notes = value;
      i += 1;
      continue;
    }
    if (arg === "--notes-file") {
      const value = argv[i + 1];
      if (!value) fail("--notes-file requires a file path");
      args.notesFile = value;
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
  if (args.notes && args.notesFile) {
    fail("Use either --notes or --notes-file, not both");
  }

  return args;
}

function run(command, args, options = {}) {
  const { cwd = REPO_ROOT, capture = false, allowFailure = false, env } = options;
  const result = spawnSync(command, args, {
    cwd,
    env: env || process.env,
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
  const result = run("which", [command], { capture: true, allowFailure: true });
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

function macosArch() {
  const res = run("uname", ["-m"], { capture: true });
  const arch = (res.stdout || "").trim();
  if (arch === "arm64") {
    return { arch: "arm64", label: "Apple Silicon" };
  }
  if (arch === "x86_64") {
    return { arch: "x86_64", label: "Intel" };
  }
  fail(`Unsupported macOS architecture: ${arch}`);
  return { arch: "", label: "" };
}

function defaultBuildNumber(versionChanged) {
  const res = run("git", ["rev-list", "--count", "HEAD"], { capture: true, allowFailure: true });
  const base = Number.parseInt((res.stdout || "").trim(), 10);
  if (Number.isFinite(base) && base > 0) {
    return String(versionChanged ? base + 1 : base);
  }
  return "1";
}

function detectSigningMode() {
  const keychain = process.env.TUKA_CODESIGN_KEYCHAIN || "";
  const securityArgs = ["find-identity", "-p", "codesigning", "-v"];
  if (keychain) {
    securityArgs.push(keychain);
  }
  const res = run("security", securityArgs, { capture: true, allowFailure: true });
  const identityList = res.stdout || "";

  let target = process.env.TUKA_CODESIGN_IDENTITY || "";
  if (!target && process.env.TUKA_SKIP_IDENTITY_PIN !== "1") {
    const pinFile = path.join(
      os.homedir(),
      "Library",
      "Application Support",
      "Tuka",
      "codesign-identity",
    );
    if (fs.existsSync(pinFile)) {
      target = fs.readFileSync(pinFile, "utf8").trim();
    }
  }
  if (!target) {
    target = "Tuka Local Code Signing";
  }

  const matchedLine = identityList
    .split(/\r?\n/)
    .find((line) => line.includes(target));
  if (matchedLine && matchedLine.includes("Developer ID Application:")) {
    return "developer-id";
  }
  return "login-keychain";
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
    fail(
      `GitHub CLI is not authenticated. Run \`gh auth login\` first.${detail ? `\n${detail}` : ""}`,
    );
  }
}

function fetchMacosTags(remote) {
  run("git", ["fetch", remote, "refs/tags/macos-v*:refs/tags/macos-v*"], {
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

function previousMacosTag(tagName) {
  const result = run(
    "git",
    ["tag", "--list", "v*+macos", "macos-v*", "--sort=-version:refname"],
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

function buildBundle({ version, buildNumber, dmgPath, zipPath }) {
  fs.mkdirSync(RELEASE_DIR, { recursive: true });
  log(`Building and packaging macOS bundle ${version} (build ${buildNumber})...`);
  run(
    "bash",
    [
      path.join(REPO_ROOT, "scripts", "bundle-macos.sh"),
      "--version",
      version,
      "--build-number",
      buildNumber,
      "--output-dmg",
      dmgPath,
      "--output-zip",
      zipPath,
    ],
    {
      env: {
        ...process.env,
        TMPDIR: "/private/tmp",
      },
    },
  );

  if (!fs.existsSync(dmgPath)) {
    fail(`Bundle finished but DMG is missing: ${dmgPath}`);
  }
  if (!fs.existsSync(zipPath)) {
    fail(`Bundle finished but ZIP is missing: ${zipPath}`);
  }

  const plistPath = path.join(APP_DIR, "Contents", "Info.plist");
  if (fs.existsSync(plistPath)) {
    const plistText = fs.readFileSync(plistPath, "utf8");
    if (!plistText.includes(`<string>${version}</string>`)) {
      fail(`Info.plist in ${APP_DIR} does not contain expected version ${version}`);
    }
  }
}

function writeChecksums({ dmgName, dmgPath, zipName, zipPath }) {
  const dmgDigest = sha256File(dmgPath);
  const zipDigest = sha256File(zipPath);
  const sumsPath = path.join(RELEASE_DIR, "SHA256SUMS.txt");
  const content = `${dmgDigest}  ${dmgName}\n${zipDigest}  ${zipName}\n`;
  fs.writeFileSync(sumsPath, content, "utf8");
  log(`SHA-256 ${dmgDigest}  ${dmgName}`);
  log(`SHA-256 ${zipDigest}  ${zipName}`);
  return { sumsPath, dmgDigest, zipDigest, sumsContent: content.trimEnd() };
}

function commitSubject(tagName) {
  const subject = `chore(macos): release ${tagName}`;
  if (subject.length > 72) {
    fail(`Commit subject exceeds 72 characters (${subject.length}): ${subject}`);
  }
  return subject;
}

function buildReleaseNotes({
  version,
  arch,
  archLabel,
  dmgName,
  zipName,
  sumsContent,
  signingMode,
  customNotes,
  tagName,
  previousTag,
}) {
  const lines = [
    `## Tuka Desktop for macOS (v${version})`,
    "",
    `### 安装包（${archLabel} \`${arch}\`）`,
    `- \`${dmgName}\`：双击打开后将 \`Tuka.app\` 拖入 \`Applications\`。`,
    `- \`${zipName}\`：免挂载压缩包，解压后可将 \`Tuka.app\` 移至 \`/Applications\`。`,
    "",
    `> **签名提示**：当前构建未经过 Apple 公证（签名模式：\`${signingMode}\`）。首次打开若被 macOS Gatekeeper 拦截，请在弹窗点「完成」后前往「系统设置 → 隐私与安全性」点「仍要打开」（旧版 macOS 也可在访达中右键 \`Tuka.app\` 选择「打开」）。成功启动后 Tuka 会自动清除隔离属性，之后可直接双击。若仍无法打开，再在终端执行：`,
    "> ```bash",
    "> xattr -dr com.apple.quarantine /Applications/Tuka.app",
    "> ```",
    "",
  ];

  if (customNotes) {
    lines.push("### 更新说明", "", customNotes.trim(), "");
  }

  lines.push("### SHA-256 校验", "```text", sumsContent, "```");

  const repoRes = run("gh", ["repo", "view", "--json", "nameWithOwner", "-q", ".nameWithOwner"], {
    capture: true,
    allowFailure: true,
  });
  const repo = (repoRes.stdout || "").trim();
  if (repoRes.status === 0 && repo) {
    const genArgs = [
      "api",
      `repos/${repo}/releases/generate-notes`,
      "-f",
      `tag_name=${tagName}`,
    ];
    if (previousTag) {
      genArgs.push("-f", `previous_tag_name=${previousTag}`);
    }
    genArgs.push("--jq", ".body");

    const notes = run("gh", genArgs, { capture: true, allowFailure: true });
    const body = (notes.stdout || "").trim();
    if (notes.status === 0 && body) {
      lines.push("", "---", "", body);
    } else {
      log("Skipped auto-generated notes (GitHub generate-notes failed).");
    }
  }

  const notesPath = path.join(os.tmpdir(), `tuka-macos-release-notes-${process.pid}.md`);
  fs.writeFileSync(notesPath, `${lines.join("\n")}\n`, "utf8");
  return notesPath;
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  if (process.platform !== "darwin") {
    fail("macOS releases are built and published locally on macOS, not via GitHub Actions.");
  }

  ensureCommand("git");
  ensureCommand("bash");
  if (!args.skipRelease && !args.noPush) {
    ensureCommand("gh");
  }
  ensureCleanGit(args.allowDirty);

  let customNotes = args.notes || "";
  if (args.notesFile) {
    if (!fs.existsSync(args.notesFile)) {
      fail(`--notes-file does not exist: ${args.notesFile}`);
    }
    customNotes = fs.readFileSync(args.notesFile, "utf8").trim();
  }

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
  const { arch, label: archLabel } = macosArch();
  const versionChanged = nextVersion !== currentVersion;
  const buildNumber = args.buildNumber || defaultBuildNumber(versionChanged);
  const dmgName = `Tuka-v${nextVersion}-macos-${arch}.dmg`;
  const zipName = `Tuka-v${nextVersion}-macos-${arch}.zip`;
  const dmgPath = path.join(RELEASE_DIR, dmgName);
  const zipPath = path.join(RELEASE_DIR, zipName);
  const signingMode = detectSigningMode();
  const publish = !args.skipRelease && !args.noPush;

  log(`Current desktop version: ${currentVersion}`);
  log(`Target macOS release version: ${nextVersion} (build ${buildNumber})`);
  log(`Git tag: ${tagName}`);
  log(`Artifacts: dist/release/${dmgName}, dist/release/${zipName}`);
  log(`Signing mode: ${signingMode}`);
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
  log(`Build bundle: ${args.skipBuild ? "no (--skip-build)" : "yes"}`);
  log(`Push to ${args.remote}: ${args.noPush ? "no (--no-push)" : "yes"}`);
  log(`GitHub Release: ${publish ? "yes (local gh release create, not GitHub Actions)" : "no"}`);

  if (args.dryRun) {
    log("Dry-run mode enabled. No files modified and no build, commit, tag, or push executed.");
    return;
  }

  if (!args.noPush) {
    fetchMacosTags(args.remote);
  }
  if (tagExistsLocally(tagName)) {
    fail(
      `Local tag already exists: ${tagName}. Use --bump patch|minor|major or --version <X.Y.Z>.`,
    );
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
    log(
      `Updated desktop/Cargo.toml${hasCargoLock ? " and desktop/Cargo.lock" : ""} to ${nextVersion} before build`,
    );
  }

  if (args.skipBuild) {
    if (!fs.existsSync(dmgPath) || !fs.existsSync(zipPath)) {
      fail(`--skip-build requires existing artifacts at ${dmgPath} and ${zipPath}`);
    }
    log(`Reusing existing artifacts: ${dmgName}, ${zipName}`);
  } else {
    buildBundle({ version: nextVersion, buildNumber, dmgPath, zipPath });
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

  const checksums = writeChecksums({ dmgName, dmgPath, zipName, zipPath });

  if (versionChanged) {
    run("git", ["add", "--", ...filesToStage]);
    run("git", ["commit", "-m", commitSubject(tagName)]);
    onFailCleanup = null;
    log(`Committed shared desktop version update for ${tagName}`);
  }

  run("git", ["tag", "-a", tagName, "-m", `Release Tuka macOS v${nextVersion}`]);
  log(`Created annotated tag ${tagName}`);

  if (args.noPush) {
    log("Skipped pushing and publishing (--no-push).");
    log(`  git push ${args.remote} HEAD && git push ${args.remote} ${tagName}`);
    log(
      `  gh release create ${tagName} ${dmgPath} ${zipPath} ${checksums.sumsPath} --title "Tuka macOS v${nextVersion}" --latest=false`,
    );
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

  const previousTag = previousMacosTag(tagName);
  const notesPath = buildReleaseNotes({
    version: nextVersion,
    arch,
    archLabel,
    dmgName,
    zipName,
    sumsContent: checksums.sumsContent,
    signingMode,
    customNotes,
    tagName,
    previousTag,
  });

  try {
    const existsRes = run("gh", ["release", "view", tagName], {
      capture: true,
      allowFailure: true,
    });
    if (existsRes.status === 0) {
      log(`Release ${tagName} already exists; uploading assets with --clobber and updating notes...`);
      run("gh", ["release", "upload", tagName, dmgPath, zipPath, checksums.sumsPath, "--clobber"]);
      run("gh", [
        "release",
        "edit",
        tagName,
        "--title",
        `Tuka macOS v${nextVersion}`,
        "--notes-file",
        notesPath,
      ]);
    } else {
      const ghArgs = [
        "release",
        "create",
        tagName,
        dmgPath,
        zipPath,
        checksums.sumsPath,
        "--title",
        `Tuka macOS v${nextVersion}`,
        "--notes-file",
        notesPath,
        "--latest=false",
      ];
      if (parseSemver(nextVersion)?.prerelease) {
        ghArgs.push("--prerelease");
      }
      run("gh", ghArgs);
    }
  } finally {
    fs.rmSync(notesPath, { force: true });
  }

  log(`Published GitHub Release ${tagName} locally without using GitHub Actions.`);
}

main();
