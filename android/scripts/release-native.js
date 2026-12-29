#!/usr/bin/env node

const versions = require("../../scripts/release-version.cjs");

const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const zlib = require("node:zlib");
const { spawnSync } = require("node:child_process");

const SCRIPT_DIR = __dirname;
const NATIVE_DIR = path.resolve(SCRIPT_DIR, "..");
const LEGACY_REPO_ROOT = path.resolve(NATIVE_DIR, "..");
const REPO_ROOT = fs.existsSync(path.join(NATIVE_DIR, ".git"))
  ? NATIVE_DIR
  : LEGACY_REPO_ROOT;
const VERSION_PROPERTIES_PATH = path.join(NATIVE_DIR, "version.properties");
const DEFAULT_APK_PATH = path.join(
  NATIVE_DIR,
  "app",
  "build",
  "outputs",
  "apk",
  "prod",
  "release",
  "app-prod-release.apk",
);
const DIST_DIR = path.join(NATIVE_DIR, "dist");
const DIST_APK_PATH = path.join(DIST_DIR, "release.apk");

const DESKTOP_CARGO_TOML = path.join(REPO_ROOT, "desktop", "Cargo.toml");
const DESKTOP_CARGO_LOCK = path.join(REPO_ROOT, "desktop", "Cargo.lock");
const RELEASE_ASSET_NAME = "release.apk";

function fail(message) {
  console.error(`[release-native] ${message}`);
  process.exit(1);
}

function log(message) {
  console.log(`[release-native] ${message}`);
}

function parseArgs(argv) {
  const args = {
    bump: null,
    apkPath: DEFAULT_APK_PATH,
    remote: "origin",
    notesFile: null,
    allowDirty: false,
    dryRun: argv.includes("--dry-run") || process.env.npm_config_dry_run === "true",
    skipRelease: false,
  };

  const positionals = [];

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--alpha" || arg === "--stable") {
      args[arg.slice(2)] = true;
      continue;
    }

    if (arg === "--help" || arg === "-h") {
      printHelp();
      process.exit(0);
    }

    if (arg === "--allow-dirty") {
      args.allowDirty = true;
      continue;
    }

    if (arg === "--dry-run") {
      args.dryRun = true;
      continue;
    }

    if (arg === "--skip-release") {
      args.skipRelease = true;
      continue;
    }

    if (arg === "--version") {
      if (!argv[i + 1]) fail("--version requires X.Y.Z or X.Y.Z-alpha.N");
      args.version = argv[++i].replace(/^v/, "");
      continue;
    }
    if (arg === "--bump-version" || arg === "--bump") {
      const value = argv[i + 1];
      if (!value) fail("--bump-version requires patch, minor, or major");
      args.bump = value;
      i += 1;
      continue;
    }

    if (arg === "--apk") {
      const value = argv[i + 1];
      if (!value) fail("--apk requires a path");
      args.apkPath = value;
      i += 1;
      continue;
    }

    if (arg === "--remote") {
      const value = argv[i + 1];
      if (!value) fail("--remote requires a git remote name, e.g. origin");
      args.remote = value;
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

    if (arg.startsWith("--")) {
      fail(`Unknown argument: ${arg}`);
    }

    positionals.push(arg);
  }

  if (positionals.length > 1) {
    fail(`Unexpected positional arguments: ${positionals.join(" ")}`);
  }

  if (positionals[0]) {
    if (args.bump) {
      fail("Use either --bump-version or the legacy positional bump type, not both");
    }
    args.bump = positionals[0];
  }

  if (args.bump && !["patch", "minor", "major"].includes(args.bump)) {
    fail(
      `Unsupported semantic version bump: ${args.bump} (allowed: patch | minor | major)`,
    );
  }

  return args;
}

function printHelp() {
  console.log(`
Usage:
  node scripts/release-native.js [options]

Default behavior:
  1) Increment versionCode in version.properties; versionName follows desktop/Cargo.toml
  2) Build Android prod release APK (assembleProdRelease)
  3) Copy APK to android/dist/release.apk
  4) git commit + git tag (vX.Y.Z+android.code.N); title includes the versionCode
  5) git push commit and tag
  6) gh release create vX.Y.Z+android.code.N and upload release.apk

Options:
  --alpha                Start or increment Alpha (optional --bump patch|minor|major)
  --stable               Promote the current Alpha to Stable
  --version <ver>        Explicit shared version
  --bump, --bump-version <type>  Also bump the shared SemVer in desktop/Cargo.toml (patch | minor | major)
  --apk <path>         APK path to upload (defaults to app-prod-release.apk output path)
  --notes-file <path>  Use custom release notes file
  --remote <name>      Git remote name (default: origin)
  --allow-dirty        Allow a dirty working tree (not recommended)
  --skip-release       Skip gh release create (do version + build + git only)
  --dry-run            Print plan only, do not run mutations

Compatibility:
  A positional patch, minor, or major value is still accepted as an alias for --bump-version.
`);
}

function shouldUseShellForCommand(command) {
  return process.platform === "win32" && String(command).toLowerCase() === "npm";
}

function run(command, args, options = {}) {
  const { cwd = REPO_ROOT, capture = false, allowFailure = false } = options;
  const useShell = shouldUseShellForCommand(command);

  const result = spawnSync(command, args, {
    cwd,
    shell: useShell,
    stdio: capture ? ["inherit", "pipe", "pipe"] : "inherit",
    encoding: "utf8",
  });

  if (result.error) {
    fail(`Failed to execute command: ${command} ${args.join(" ")}\n${result.error.message}`);
  }

  if (result.status !== 0 && !allowFailure) {
    if (capture) {
      const stderr = (result.stderr || "").trim();
      if (stderr) {
        console.error(stderr);
      }
    }
    fail(`Command exited with code ${result.status}: ${command} ${args.join(" ")}`);
  }

  return result;
}

function readText(filePath) {
  try {
    return fs.readFileSync(filePath, "utf8");
  } catch (error) {
    fail(`Failed to read file: ${filePath}\n${error.message}`);
  }
}

function writeText(filePath, content) {
  try {
    fs.writeFileSync(filePath, content, "utf8");
  } catch (error) {
    fail(`Failed to write file: ${filePath}\n${error.message}`);
  }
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

function tagExistsLocally(tagName) {
  const res = run("git", ["rev-parse", "-q", "--verify", `refs/tags/${tagName}`], {
    capture: true,
    allowFailure: true,
    cwd: REPO_ROOT,
  });
  return res.status === 0;
}

function parseVersionCodeFromProperties(content) {
  const match = String(content).match(/^\s*versionCode\s*=\s*(\d+)\s*$/m);
  if (!match) {
    return null;
  }
  return Number(match[1]);
}

function parseVersionNameFromProperties(content) {
  const match = String(content).match(/^\s*versionName\s*=\s*(\S+)\s*$/m);
  if (!match) {
    return null;
  }
  return match[1];
}

function replaceVersionInProperties(content, versionName, versionCode) {
  let next = String(content);
  let replacedVersionCode = false;
  let replacedVersionName = false;

  next = next.replace(/^\s*versionCode\s*=\s*\d+\s*$/m, () => {
    replacedVersionCode = true;
    return `versionCode = ${versionCode}`;
  });

  next = next.replace(/^\s*versionName\s*=\s*\S+\s*$/m, () => {
    replacedVersionName = true;
    return `versionName = ${versionName}`;
  });

  if (!replacedVersionCode || !replacedVersionName) {
    fail("Could not find versionCode/versionName in version.properties");
  }

  return next;
}

function readReleaseVersionFromProperties(filePath) {
  ensureFileExists(filePath, "Version file");
  const versionPropertiesText = readText(filePath);
  const versionCode = parseVersionCodeFromProperties(versionPropertiesText);

  if (!Number.isInteger(versionCode) || versionCode < 1) {
    fail("versionCode in version.properties must be an integer >= 1");
  }

  return {
    versionPropertiesText,
    versionCode,
  };
}

function resolvePathMaybeRelative(inputPath) {
  if (path.isAbsolute(inputPath)) {
    return inputPath;
  }
  return path.resolve(REPO_ROOT, inputPath);
}

function ensureCleanGit(allowDirty) {
  const result = run("git", ["status", "--porcelain"], { capture: true });
  const output = (result.stdout || "").trim();
  if (output && !allowDirty) {
    fail(
      "Git working tree is not clean. Commit or stash changes first, or use --allow-dirty.\n" + output,
    );
  }
}

function ensureCommandInstalled(command, versionArgs = ["--version"]) {
  const result = run(command, versionArgs, { capture: true, allowFailure: true });
  if (result.error || result.status !== 0) {
    fail(`Command not found: ${command}`);
  }
}

function ensureGhAuth() {
  const result = run("gh", ["auth", "status"], {
    capture: true,
    allowFailure: true,
  });
  if (result.status !== 0) {
    const stderr = (result.stderr || "").trim();
    fail(`gh is not authenticated. Run "gh auth login" first.\n${stderr}`);
  }
}

function ensureFileExists(filePath, label) {
  if (!fs.existsSync(filePath)) {
    fail(`${label} does not exist: ${filePath}`);
  }
}

function ensureNoForbiddenLocalConfig() {
  for (const key of ["TUKA_DEFAULT_TOKEN", "ORG_GRADLE_PROJECT_TUKA_DEFAULT_TOKEN"]) {
    if ((process.env[key] || "").trim().length > 0) {
      fail(`Refusing to release: environment variable ${key} must not be set during Android release builds`);
    }
  }
  for (const rel of ["gradle.properties", "local.properties"]) {
    const propsPath = path.join(NATIVE_DIR, rel);
    if (!fs.existsSync(propsPath)) continue;
    const text = readText(propsPath);
    if (/^\s*TUKA_DEFAULT_TOKEN\s*=/m.test(text)) {
      fail(`Refusing to release: android/${rel} must not define TUKA_DEFAULT_TOKEN`);
    }
  }
}

function verifyBuildConfigHasNoDaemonToken() {
  const buildConfigPath = path.join(
    NATIVE_DIR,
    "app",
    "build",
    "generated",
    "source",
    "buildConfig",
    "prod",
    "release",
    "com",
    "arloor",
    "tuka",
    "BuildConfig.java",
  );
  if (!fs.existsSync(buildConfigPath)) {
    fail(`Expected prod release BuildConfig.java not found at ${buildConfigPath}`);
  }
  const buildConfigText = readText(buildConfigPath);
  for (const forbidden of ["TUKA_DEFAULT_TOKEN", "TUKA_DEFAULT_URL"]) {
    if (buildConfigText.includes(forbidden)) {
      fail(`Generated prod release BuildConfig.java must not contain ${forbidden}`);
    }
  }
}

function readZipDexEntries(apkBuffer) {
  // Locate End of Central Directory (EOCD) signature 0x06054b50 from the tail (max comment 65535B).
  const minOffset = Math.max(0, apkBuffer.length - 22 - 65535);
  let eocdOffset = -1;
  for (let i = apkBuffer.length - 22; i >= minOffset; i -= 1) {
    if (apkBuffer.readUInt32LE(i) === 0x06054b50) {
      eocdOffset = i;
      break;
    }
  }
  if (eocdOffset < 0) {
    fail("Invalid APK archive: ZIP End-of-Central-Directory record not found");
  }

  const totalEntries = apkBuffer.readUInt16LE(eocdOffset + 10);
  const cdSize = apkBuffer.readUInt32LE(eocdOffset + 12);
  const cdOffset = apkBuffer.readUInt32LE(eocdOffset + 16);
  const cdEnd = cdOffset + cdSize;
  if (cdEnd > apkBuffer.length) {
    fail("Invalid APK archive: Central Directory exceeds file bounds");
  }

  const dexEntries = [];
  let offset = cdOffset;
  for (let idx = 0; idx < totalEntries && offset < cdEnd; idx += 1) {
    if (apkBuffer.readUInt32LE(offset) !== 0x02014b50) {
      fail(`Invalid APK archive: bad Central Directory header at offset ${offset}`);
    }
    const compressionMethod = apkBuffer.readUInt16LE(offset + 10);
    const compressedSize = apkBuffer.readUInt32LE(offset + 20);
    const uncompressedSize = apkBuffer.readUInt32LE(offset + 24);
    const nameLen = apkBuffer.readUInt16LE(offset + 28);
    const extraLen = apkBuffer.readUInt16LE(offset + 30);
    const commentLen = apkBuffer.readUInt16LE(offset + 32);
    const localHeaderOffset = apkBuffer.readUInt32LE(offset + 42);
    const name = apkBuffer.toString("utf8", offset + 46, offset + 46 + nameLen);
    offset += 46 + nameLen + extraLen + commentLen;

    if (!/^classes\d*\.dex$/.test(name)) {
      continue;
    }
    if (apkBuffer.readUInt32LE(localHeaderOffset) !== 0x04034b50) {
      fail(`Invalid APK archive: bad Local File Header for ${name}`);
    }
    const localNameLen = apkBuffer.readUInt16LE(localHeaderOffset + 26);
    const localExtraLen = apkBuffer.readUInt16LE(localHeaderOffset + 28);
    const dataStart = localHeaderOffset + 30 + localNameLen + localExtraLen;
    const rawSlice = apkBuffer.subarray(dataStart, dataStart + compressedSize);

    let content;
    if (compressionMethod === 0) {
      content = rawSlice;
    } else if (compressionMethod === 8) {
      content = zlib.inflateRawSync(rawSlice);
    } else {
      fail(`Unsupported ZIP compression method ${compressionMethod} for ${name}`);
    }
    if (content.length !== uncompressedSize) {
      fail(`Decompressed size mismatch for ${name}: expected ${uncompressedSize}, got ${content.length}`);
    }
    dexEntries.push({ name, content });
  }

  return dexEntries;
}

function verifyApkHasNoForbiddenSecrets(apkFilePath) {
  const apkBuffer = fs.readFileSync(apkFilePath);
  const dexEntries = readZipDexEntries(apkBuffer);
  if (dexEntries.length === 0) {
    fail(`Refusing to release APK: no classes*.dex entries found inside ${apkFilePath}`);
  }

  const forbiddenLiterals = [
    "TUKA_DEFAULT_TOKEN",
    "TUKA_DEFAULT_URL",
    "https://tuke.arloor.com/tuka",
    "https://tuka.arloor.com/tuka",
  ];
  let totalBytes = 0;
  for (const entry of dexEntries) {
    totalBytes += entry.content.length;
    for (const literal of forbiddenLiterals) {
      if (entry.content.includes(Buffer.from(literal, "utf8"))) {
        fail(`Refusing to release APK: forbidden literal "${literal}" found in decompressed ${entry.name}`);
      }
    }
  }
  log(
    `DEX secret scan passed: verified ${dexEntries.length} decompressed dex file(s) (${(totalBytes / 1024 / 1024).toFixed(2)} MiB)`,
  );
}

function createReleaseApkTempCopy(sourceApkPath) {
  const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), "tuka-android-release-"));
  const tempApkPath = path.join(tempDir, RELEASE_ASSET_NAME);
  fs.copyFileSync(sourceApkPath, tempApkPath);
  return {
    tempDir,
    tempApkPath,
    cleanup() {
      try {
        fs.rmSync(tempDir, { recursive: true, force: true });
      } catch {
        // ignore cleanup error
      }
    },
  };
}

function normalizeRelativePathForGit(filePath) {
  return path.relative(REPO_ROOT, filePath).replace(/\\/g, "/");
}

function main() {
  const args = parseArgs(process.argv.slice(2));

  ensureCommandInstalled("git");
  ensureCommandInstalled("node");
  if (!args.dryRun && !args.skipRelease) {
    ensureCommandInstalled("gh");
  }
  if (!args.dryRun) ensureCleanGit(args.allowDirty);
  if (!args.dryRun && !args.skipRelease) {
    ensureGhAuth();
  }

  const releaseVersion = readReleaseVersionFromProperties(VERSION_PROPERTIES_PATH);
  const cargoTomlText = readText(DESKTOP_CARGO_TOML);
  const currentVersion = readDesktopCargoVersion(cargoTomlText);
  const currentVersionCode = releaseVersion.versionCode;
  const versionPropertiesText = releaseVersion.versionPropertiesText;

  const nextVersionCode = currentVersionCode + 1;
  let plan;
  try {
    plan = versions.releasePlan(currentVersion, args, "android", nextVersionCode);
  } catch (error) {
    fail(error.message);
  }
  const { nextVersion, tagName, flags } = plan;
  log(`GitHub flags: ${flags.join(" ")}`);
  const versionChanged = nextVersion !== currentVersion;
  const releaseTitle = `Tuka Android v${nextVersion} (code ${nextVersionCode})`;
  const apkPath = resolvePathMaybeRelative(args.apkPath);
  const notesFilePath = args.notesFile ? resolvePathMaybeRelative(args.notesFile) : null;

  const localTagCheck = run("git", ["rev-parse", "-q", "--verify", `refs/tags/${tagName}`], {
    capture: true,
    allowFailure: true,
  });
  if (localTagCheck.status === 0) {
    fail(`Local tag already exists: ${tagName}`);
  }

  if (notesFilePath) {
    ensureFileExists(notesFilePath, "Release notes file");
  }

  log(`Current version: ${currentVersion} (${currentVersionCode})`);
  log(`Next version: ${nextVersion} (${nextVersionCode})`);
  log(
    versionChanged
      ? `Semantic version changed: ${nextVersion} (shared desktop/Cargo.toml)`
      : "Semantic version unchanged (versionCode-only release)",
  );
  if (
    versionChanged &&
    !tagExistsLocally(`v${currentVersion}+macos`) &&
    !tagExistsLocally(`macos-v${currentVersion}`)
  ) {
    log(
      `Warning: macOS tag for ${currentVersion} does not exist. Bumping skips a macOS release at ${currentVersion}.`,
    );
  }
  if (
    versionChanged &&
    !tagExistsLocally(`v${currentVersion}+windows`) &&
    !tagExistsLocally(`Windows-v${currentVersion}`)
  ) {
    log(
      `Warning: Windows tag for ${currentVersion} does not exist. Bumping skips a Windows release at ${currentVersion}.`,
    );
  }
  log(`Tag: ${tagName}`);
  log(`APK source path: ${apkPath}`);
  log(`APK dist path: ${DIST_APK_PATH}`);
  log(`Git remote: ${args.remote}`);
  if (args.skipRelease) {
    log("GitHub Release creation is disabled (--skip-release)");
  }

  if (args.dryRun) {
    log("Dry-run mode enabled. No files modified and no build, commit, tag, or push executed.");
    return;
  }

  if (`chore(android): release ${tagName}`.length > 72) fail("Commit subject exceeds 72 characters");
  ensureNoForbiddenLocalConfig();

  const filesToStage = [normalizeRelativePathForGit(VERSION_PROPERTIES_PATH)];
  if (versionChanged) {
    writeText(DESKTOP_CARGO_TOML, replaceDesktopCargoVersion(cargoTomlText, nextVersion));
    filesToStage.push("desktop/Cargo.toml");
    if (fs.existsSync(DESKTOP_CARGO_LOCK)) {
      const cargoLockText = readText(DESKTOP_CARGO_LOCK);
      writeText(DESKTOP_CARGO_LOCK, replaceDesktopCargoLockVersion(cargoLockText, nextVersion));
      filesToStage.push("desktop/Cargo.lock");
    }
    log(`Updated desktop/Cargo.toml to ${nextVersion}`);
  }

  const nextVersionPropertiesText = replaceVersionInProperties(
    versionPropertiesText,
    nextVersion,
    nextVersionCode,
  );
  writeText(VERSION_PROPERTIES_PATH, nextVersionPropertiesText);
  log("Wrote version updates to version.properties");

  log("Building Android prod release APK...");
  run("node", ["scripts/run-gradle.js", "assembleProdRelease"], { cwd: NATIVE_DIR });
  ensureFileExists(apkPath, "Built APK");
  verifyBuildConfigHasNoDaemonToken();
  verifyApkHasNoForbiddenSecrets(apkPath);
  log("Android prod release APK build completed");

  fs.mkdirSync(DIST_DIR, { recursive: true });
  fs.copyFileSync(apkPath, DIST_APK_PATH);
  log(`Copied APK to ${DIST_APK_PATH}`);

  run("git", ["add", ...filesToStage], { cwd: REPO_ROOT });
  run("git", ["commit", "-m", `chore(android): release ${tagName}`], { cwd: REPO_ROOT });
  run("git", ["tag", "-a", tagName, "-m", releaseTitle], { cwd: REPO_ROOT });
  log("Created commit and tag");

  run("git", ["push", args.remote, "HEAD"], { cwd: REPO_ROOT });
  run("git", ["push", args.remote, tagName], { cwd: REPO_ROOT });
  log("Pushed commit and tag");

  if (args.skipRelease) {
    return;
  }

  const tempCopy = createReleaseApkTempCopy(DIST_APK_PATH);
  try {
    const ghArgs = [
      "release",
      "create",
      tagName,
      tempCopy.tempApkPath,
      "--title",
      releaseTitle,
      ...flags,
    ];
    if (notesFilePath) {
      ghArgs.push("--notes-file", notesFilePath);
    } else {
      const tags = run("git", ["tag", "--list", "v*+*code.*"], { capture: true }).stdout;
      const previous = versions.previousTag(tags, "android", nextVersion, nextVersionCode);
      ghArgs.push("--generate-notes");
      if (previous) ghArgs.push("--notes-start-tag", previous);
    }
    run("gh", ghArgs, { cwd: REPO_ROOT });
    log(`GitHub Release created: ${tagName} (asset: ${RELEASE_ASSET_NAME})`);
  } finally {
    tempCopy.cleanup();
  }
}

main();
