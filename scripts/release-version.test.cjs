const test = require("node:test");
const assert = require("node:assert/strict");
const { releasePlan, previousTag } = require("./release-version.cjs");

for (const platform of ["macos", "windows", "android"]) {
  test(`${platform}: first Alpha, follow, increment and promote`, () => {
    const plan = (current, args, code = 259) => releasePlan(current, args, platform, code);
    const first = plan("0.1.56", { alpha: true });
    assert.equal(first.nextVersion, "0.1.57-alpha.1");
    assert.equal(first.tagName, `v0.1.57-alpha.1+${platform === "android" ? "android.code.259" : platform}`);
    assert.deepEqual(first.flags, ["--prerelease", "--latest=false"]);
    assert.deepEqual(plan(first.nextVersion, {}), first);
    assert.equal(plan("0.1.57-alpha.9", { alpha: true }).nextVersion, "0.1.57-alpha.10");
    const stable = plan("0.1.57-alpha.10", { stable: true }, 270);
    assert.equal(stable.nextVersion, "0.1.57");
    assert.deepEqual(stable.flags, [platform === "android" ? "--latest" : "--latest=false"]);
    assert.equal(plan("0.1.57", { bump: "minor", alpha: true }).nextVersion, "0.2.0-alpha.1");
    assert.equal(plan("0.1.57", { bump: "major" }).nextVersion, "1.0.0");
  });
}

test("reject conflicting flags, malformed versions, accidental promotion and downgrades", () => {
  const plan = args => releasePlan("0.1.57-alpha.10", args, "macos");
  for (const args of [{ alpha: true, stable: true }, { bump: "patch" }, { stable: true, bump: "minor" },
    { version: "0.1.58", alpha: true }, { version: "0.1.58", stable: true }]) {
    assert.throws(() => plan(args));
  }
  for (const version of ["0.1.56", "0.1.57-alpha.2", "0.1.58-alpha.0", "0.1.58-alpha.01",
    "0.1.58-alpha", "0.1.58-beta.2", "0.1.58+windows", "0.01.58"]) {
    assert.throws(() => plan({ version }));
  }
  assert.throws(() => releasePlan("0.1.57", { stable: true }, "windows"));
  assert.throws(() => releasePlan("0.1.57", {}, "android", 0));
});

test("notes start from previous same-platform Stable, or most recent eligible Alpha", () => {
  const tags = ["v0.1.56+macos", "v0.1.57-alpha.10+macos", "v0.1.57-alpha.2+macos", "v0.1.57+macos",
    "Windows-v0.1.55", "v0.1.57-alpha.1+windows", "v1.1.20+code.214", "v0.1.56+android.code.258",
    "v0.1.57-alpha.1+android.code.259", "v0.1.57+android.code.260"].join("\n");
  assert.equal(previousTag(tags, "macos", "0.1.57"), "v0.1.56+macos");
  assert.equal(previousTag(tags, "macos", "0.1.57-alpha.11"), "v0.1.57-alpha.10+macos");
  assert.equal(previousTag(tags, "windows", "0.1.57"), "Windows-v0.1.55");
  assert.equal(previousTag(tags, "android", "0.1.57", 260), "v0.1.56+android.code.258");
  assert.equal(previousTag(tags, "android", "0.1.57-alpha.2", 260), "v0.1.57-alpha.1+android.code.259");
  assert.equal(previousTag(tags, "android", "0.1.57", 261), "v0.1.57+android.code.260");
});
