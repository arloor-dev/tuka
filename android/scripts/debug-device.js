#!/usr/bin/env node

const fs = require("node:fs");
const path = require("node:path");
const { spawn, spawnSync } = require("node:child_process");

const projectRoot = path.resolve(__dirname, "..");
const isWindows = process.platform === "win32";
const unixGradleWrapper = "gradlew";
const windowsGradleWrapper = "gradlew.bat";
const adbBinary = isWindows ? "adb.exe" : "adb";
const installTask = "installProdDebug";
const packageName = "com.anonymous.stocknative.debug";
const signatureMismatchMarkers = [
  "INSTALL_FAILED_UPDATE_INCOMPATIBLE",
  "signatures do not match newer version",
];

function printUsage() {
  console.log(
    [
      "Usage: node scripts/debug-device.js",
      "",
      "Only prod debug variant is supported.",
    ].join("\n")
  );
}

function run(command, args, options = {}) {
  const useShell =
    typeof options.shell === "boolean"
      ? options.shell
      : isWindows && command.toLowerCase().endsWith(".bat");

  return spawnSync(command, args, {
    cwd: projectRoot,
    shell: useShell,
    ...options,
  });
}

function runWithLiveOutput(command, args, options = {}) {
  const useShell =
    typeof options.shell === "boolean"
      ? options.shell
      : isWindows && command.toLowerCase().endsWith(".bat");

  return new Promise((resolve) => {
    const child = spawn(command, args, {
      cwd: projectRoot,
      shell: useShell,
      stdio: ["inherit", "pipe", "pipe"],
      ...options,
    });

    let tail = "";
    const maxTailChars = 32768;
    const appendTail = (chunk) => {
      tail = `${tail}${chunk}`.slice(-maxTailChars);
    };

    child.stdout.on("data", (data) => {
      const text = data.toString();
      process.stdout.write(text);
      appendTail(text);
    });

    child.stderr.on("data", (data) => {
      const text = data.toString();
      process.stderr.write(text);
      appendTail(text);
    });

    child.on("error", (error) => {
      resolve({ error, status: 1, tail });
    });

    child.on("close", (status) => {
      resolve({
        error: null,
        status: typeof status === "number" ? status : 1,
        tail,
      });
    });
  });
}

function resolveGradleRunner() {
  if (isWindows) {
    return {
      command: windowsGradleWrapper,
      prefixArgs: [],
      shell: true,
    };
  }

  const wrapperPath = path.join(projectRoot, unixGradleWrapper);
  try {
    fs.accessSync(wrapperPath, fs.constants.X_OK);
    return {
      command: `./${unixGradleWrapper}`,
      prefixArgs: [],
      shell: false,
    };
  } catch {
    return {
      command: "sh",
      prefixArgs: [unixGradleWrapper],
      shell: false,
    };
  }
}

function runOrExit(command, args, title) {
  const result = run(command, args, { stdio: "inherit" });

  if (result.error) {
    console.error(`[android-debug] ${title} failed: ${result.error.message}`);
    process.exit(1);
  }

  if (result.status !== 0) {
    process.exit(typeof result.status === "number" ? result.status : 1);
  }
}

function isSignatureMismatchInstallError(text) {
  return signatureMismatchMarkers.some((marker) => text.includes(marker));
}

function uninstallPackageOnDevice(adbPath, serial) {
  const result = run(adbPath, ["-s", serial, "uninstall", packageName], {
    encoding: "utf8",
  });
  const output = `${result.stdout || ""}${result.stderr || ""}`;
  const normalizedOutput = output.trim();

  if (result.error) {
    console.warn(
      `[android-debug] Failed to uninstall ${packageName} on ${serial}: ${result.error.message}`
    );
    return false;
  }

  if (result.status === 0) {
    console.log(`[android-debug] Uninstalled ${packageName} on ${serial}.`);
    return true;
  }

  if (/Unknown package/i.test(normalizedOutput)) {
    console.log(`[android-debug] ${packageName} not installed on ${serial}, skipping uninstall.`);
    return true;
  }

  const details = normalizedOutput || `exit code ${result.status}`;
  console.warn(`[android-debug] Uninstall failed on ${serial}: ${details}`);
  return false;
}

function decodeSdkDir(raw) {
  return raw.replace(/\\:/g, ":").replace(/\\\\/g, "\\");
}

function readSdkDirFromLocalProperties() {
  const localPropertiesPath = path.join(projectRoot, "local.properties");

  if (!fs.existsSync(localPropertiesPath)) {
    return "";
  }

  const content = fs.readFileSync(localPropertiesPath, "utf8");
  const line = content
    .split(/\r?\n/)
    .find((entry) => entry.trim().startsWith("sdk.dir="));

  if (!line) {
    return "";
  }

  const sdkDirRaw = line.slice(line.indexOf("=") + 1).trim();
  return decodeSdkDir(sdkDirRaw);
}

function existsFile(filePath) {
  try {
    return fs.existsSync(filePath) && fs.statSync(filePath).isFile();
  } catch {
    return false;
  }
}

function canRun(command) {
  const result = run(command, ["version"], { stdio: "ignore" });
  return !result.error && result.status === 0;
}

function resolveAdbPath() {
  if (process.env.ADB_PATH && existsFile(process.env.ADB_PATH)) {
    return process.env.ADB_PATH;
  }

  if (canRun(adbBinary)) {
    return adbBinary;
  }

  const sdkCandidates = [
    process.env.ANDROID_HOME,
    process.env.ANDROID_SDK_ROOT,
    readSdkDirFromLocalProperties(),
    process.env.LOCALAPPDATA ? path.join(process.env.LOCALAPPDATA, "Android", "Sdk") : "",
    process.env.USERPROFILE ? path.join(process.env.USERPROFILE, "AppData", "Local", "Android", "Sdk") : "",
    process.env.HOME ? path.join(process.env.HOME, "Android", "Sdk") : "",
  ].filter(Boolean);

  for (const sdkPath of sdkCandidates) {
    const adbPath = path.join(sdkPath, "platform-tools", adbBinary);
    if (existsFile(adbPath) && canRun(adbPath)) {
      return adbPath;
    }
  }

  return "";
}

function getConnectedDevices(adbPath) {
  const result = run(adbPath, ["devices"], { encoding: "utf8" });

  if (result.error || result.status !== 0) {
    return [];
  }

  return (result.stdout || "")
    .split(/\r?\n/)
    .slice(1)
    .map((line) => line.trim())
    .filter(Boolean)
    .map((line) => line.split(/\s+/))
    .filter((parts) => parts.length >= 2 && parts[1] === "device")
    .map((parts) => parts[0]);
}

const rawArg = process.argv[2];
if (rawArg === "-h" || rawArg === "--help") {
  printUsage();
  process.exit(0);
}
if (rawArg) {
  console.error(`[android-debug] Unexpected argument: ${rawArg}`);
  printUsage();
  process.exit(1);
}

async function main() {
  console.log("[android-debug] Building and installing prod debug APK...");
  const gradleRunner = resolveGradleRunner();
  const installArgs = [...gradleRunner.prefixArgs, installTask];

  let installResult = await runWithLiveOutput(gradleRunner.command, installArgs, {
    shell: gradleRunner.shell,
  });

  if (installResult.error) {
    console.error(
      `[android-debug] Gradle task ${installTask} failed: ${installResult.error.message}`
    );
    process.exit(1);
  }

  if (installResult.status !== 0 && isSignatureMismatchInstallError(installResult.tail)) {
    const adbPathForRetry = resolveAdbPath();
    if (!adbPathForRetry) {
      console.error(
        "[android-debug] Detected signature mismatch, but adb was not found for automatic uninstall."
      );
      process.exit(installResult.status);
    }

    const retryDevices = getConnectedDevices(adbPathForRetry);
    if (retryDevices.length === 0) {
      console.error(
        "[android-debug] Detected signature mismatch, but no online Android device was found for automatic uninstall."
      );
      process.exit(installResult.status);
    }

    console.log(
      `[android-debug] Signature mismatch detected. Uninstalling ${packageName} on connected devices and retrying...`
    );
    retryDevices.forEach((serial) => {
      uninstallPackageOnDevice(adbPathForRetry, serial);
    });

    installResult = await runWithLiveOutput(gradleRunner.command, installArgs, {
      shell: gradleRunner.shell,
    });
    if (installResult.error) {
      console.error(
        `[android-debug] Gradle task ${installTask} failed after retry: ${installResult.error.message}`
      );
      process.exit(1);
    }
  }

  if (installResult.status !== 0) {
    process.exit(installResult.status);
  }

  const adbPath = resolveAdbPath();
  if (!adbPath) {
    console.warn("[android-debug] APK installed, but adb was not found for auto-launch.");
    process.exit(0);
  }

  const devices = getConnectedDevices(adbPath);
  if (devices.length === 0) {
    console.warn(
      "[android-debug] APK installed, but no online Android device was found for auto-launch."
    );
    process.exit(0);
  }

  const targetDevice = process.env.ANDROID_SERIAL || devices[0];
  if (!process.env.ANDROID_SERIAL && devices.length > 1) {
    console.log(`[android-debug] Multiple devices detected, using: ${targetDevice}`);
  }

  console.log(`[android-debug] Launching ${packageName} on ${targetDevice}...`);
  runOrExit(
    adbPath,
    ["-s", targetDevice, "shell", "monkey", "-p", packageName, "-c", "android.intent.category.LAUNCHER", "1"],
    "adb launch"
  );

  console.log(`[android-debug] Ready for debugging on device ${targetDevice}.`);
}

main().catch((error) => {
  console.error(`[android-debug] Unexpected error: ${error.message}`);
  process.exit(1);
});
