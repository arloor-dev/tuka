import assert from "node:assert/strict";
import { afterEach, beforeEach, describe, it } from "node:test";
import { tukaFetch } from "~/lib/tuka-client";
import {
  deleteCustomTukaTarget,
  getTukaTargetsState,
  NO_TUKA_TARGET,
  selectTukaTarget,
  upsertCustomTukaTarget,
} from "~/lib/tuka-targets";

const legacy = "default-cloud-tuka";
const key = "tuka_web_targets_v1";
const localStorage = new Map<string, string>();
const initialWindow = Object.getOwnPropertyDescriptor(globalThis, "window");

function seed(activeTargetId: string, ids: string[]) {
  localStorage.set(key, JSON.stringify({
    activeTargetId,
    customTargets: ids.map((id) => ({ id, baseUrl: `https://${id}.example.com`, isDefault: false })),
  }));
}

describe("Tuka target selection", () => {
  beforeEach(() => {
    localStorage.clear();
    Object.defineProperty(globalThis, "window", {
      configurable: true,
      value: Object.assign(new EventTarget(), {
        localStorage: {
          getItem: (name: string) => localStorage.get(name) ?? null,
          setItem: (name: string, value: string) => localStorage.set(name, value),
        },
      }),
    });
  });

  afterEach(() => {
    if (initialWindow) Object.defineProperty(globalThis, "window", initialWindow);
    else Reflect.deleteProperty(globalThis, "window");
  });

  it("discards the retired target and flags stale session routes only on fallback", () => {
    seed(legacy, [legacy, "home", "work"]);
    const migrated = getTukaTargetsState();
    assert.deepEqual(migrated.targets.map((target) => target.id), ["home", "work"]);
    assert.equal(migrated.activeTargetId, "home");
    assert.equal(migrated.replacedActiveTarget, true);
    selectTukaTarget("work");
    const restored = getTukaTargetsState();
    assert.equal(restored.activeTarget?.id, "work");
    assert.equal(restored.replacedActiveTarget, false);
    assert.ok(!localStorage.get(key)?.includes(legacy));
  });

  it("supports a first target after a cloud-only install and deletion of the last target", async () => {
    assert.equal(getTukaTargetsState().activeTarget, null);
    seed(legacy, []);
    assert.equal(getTukaTargetsState().replacedActiveTarget, true);
    const { target } = upsertCustomTukaTarget({
      name: "Home", baseUrl: "https://home.example.com", token: "test", activate: false,
    });
    assert.equal(getTukaTargetsState().activeTargetId, target.id);
    deleteCustomTukaTarget(target.id);
    const empty = getTukaTargetsState();
    assert.equal(empty.activeTarget, null);
    assert.equal(empty.activeTargetId, "");
    assert.deepEqual(empty.targets, []);
    await assert.rejects(tukaFetch(NO_TUKA_TARGET, "sessions"), /尚未配置/);
  });
});
