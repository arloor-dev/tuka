#!/usr/bin/env node

const fs = require("node:fs");
const path = require("node:path");
const { spawnSync } = require("node:child_process");

const projectRoot = path.resolve(__dirname, "..");
const isWindows = process.platform === "win32";
const unixGradleWrapper = "gradlew";
const windowsGradleWrapper = "gradlew.bat";
const gradleArgs = process.argv.slice(2);

if (gradleArgs.length === 0) {
  console.error("[run-gradle] Missing Gradle task, e.g. assembleProdRelease");
  process.exit(1);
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
    // Fallback for repositories where gradlew execute bit was lost.
    return {
      command: "sh",
      prefixArgs: [unixGradleWrapper],
      shell: false,
    };
  }
}

const gradleRunner = resolveGradleRunner();
const result = spawnSync(gradleRunner.command, [...gradleRunner.prefixArgs, ...gradleArgs], {
  cwd: projectRoot,
  stdio: "inherit",
  shell: gradleRunner.shell,
});

if (result.error) {
  console.error(`[run-gradle] Failed to run Gradle wrapper: ${result.error.message}`);
  process.exit(1);
}

process.exit(typeof result.status === "number" ? result.status : 1);
