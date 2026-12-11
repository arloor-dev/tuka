import assert from "node:assert/strict";
import { describe, it } from "node:test";

import {
  MemoryFileCache,
  buildMemoryContent,
  filterPreparedMemories,
  formatMemoryUpdatedAt,
  isMemoryNotePayload,
  memoryBody,
  memoryCategoryHint,
  memoryCategoryLabel,
  prepareMemoryIndex,
  removeMemoryNote,
  upsertMemoryNote,
  type MemoryNote,
} from "~/lib/memory-notes";

function makeNote(overrides: Partial<MemoryNote> & { path: string; name: string }): MemoryNote {
  return {
    summary: "默认摘要",
    category: "preference",
    scope: "global",
    revision: "rev-1",
    updatedAt: "2026-12-10T10:00:00Z",
    ...overrides,
  };
}

describe("memory-notes indexing and filtering", () => {
  it("sorts once by updatedAt descending and counts categories in one pass", () => {
    const notes: MemoryNote[] = [
      makeNote({ path: "notes/a.md", name: "回答风格", category: "preference", updatedAt: "2026-12-01T08:00:00Z" }),
      makeNote({ path: "notes/b.md", name: "港股打新", category: "project", scope: "港股", updatedAt: "2026-12-10T09:00:00Z" }),
      makeNote({ path: "notes/c.md", name: "背景事实", category: "fact", updatedAt: "2026-12-05T12:00:00Z" }),
      makeNote({ path: "notes/d.md", name: "代码偏好", category: "preference", updatedAt: "2026-12-10T09:00:00Z" }),
    ];

    const prepared = prepareMemoryIndex(notes);
    assert.deepEqual(
      prepared.items.map((item) => item.note.path),
      ["notes/b.md", "notes/d.md", "notes/c.md", "notes/a.md"],
    );
    assert.deepEqual(prepared.categoryCounts, {
      preference: 2,
      project: 1,
      fact: 1,
    });
    assert.equal(prepared.items[0].categoryLabel, "项目");
    assert.equal(memoryCategoryLabel("feedback"), "反馈");
    assert.ok(memoryCategoryHint("project").length > 0);
    assert.equal(prepared.items[0].updatedAtLabel, formatMemoryUpdatedAt("2026-12-10T09:00:00Z"));
  });

  it("filters by category and case-insensitive query across name, summary, and scope", () => {
    const prepared = prepareMemoryIndex([
      makeNote({ path: "notes/a.md", name: "TypeScript 习惯", summary: "优先使用严格类型", scope: "global", category: "preference" }),
      makeNote({ path: "notes/b.md", name: "港股策略", summary: "关注新股申购", scope: "HK-IPO", category: "project" }),
    ]);

    assert.equal(filterPreparedMemories(prepared.items, "all", "").length, 2);
    assert.equal(filterPreparedMemories(prepared.items, "project", "").length, 1);
    assert.deepEqual(
      filterPreparedMemories(prepared.items, "all", "  typescript ").map((i) => i.note.path),
      ["notes/a.md"],
    );
    assert.deepEqual(
      filterPreparedMemories(prepared.items, "all", "hk-ipo").map((i) => i.note.path),
      ["notes/b.md"],
    );
    assert.deepEqual(
      filterPreparedMemories(prepared.items, "preference", "hk-ipo"),
      [],
    );
  });

  it("supports incremental upsert and remove without mutating original array", () => {
    const n1 = makeNote({ path: "notes/a.md", name: "A", revision: "r1" });
    const n2 = makeNote({ path: "notes/b.md", name: "B", revision: "r2" });
    const initial = [n1, n2];

    const n3 = makeNote({ path: "notes/c.md", name: "C", revision: "r3" });
    const added = upsertMemoryNote(initial, n3);
    assert.equal(initial.length, 2);
    assert.deepEqual(added.map((n) => n.path), ["notes/c.md", "notes/a.md", "notes/b.md"]);

    const updatedN1 = { ...n1, name: "A2", revision: "r1-new" };
    const updated = upsertMemoryNote(added, updatedN1);
    assert.equal(updated.find((n) => n.path === "notes/a.md")?.name, "A2");
    assert.equal(updated.length, 3);

    const removed = removeMemoryNote(updated, "notes/b.md");
    assert.deepEqual(removed.map((n) => n.path), ["notes/c.md", "notes/a.md"]);

    assert.equal(isMemoryNotePayload(updatedN1), true);
    assert.equal(isMemoryNotePayload({ path: "" }), false);
  });
});

describe("MemoryFileCache", () => {
  it("hits only on matching target, path, and revision, and evicts LRU entries", () => {
    const cache = new MemoryFileCache(2);
    const contentA = buildMemoryContent({
      name: "A",
      summary: "SA",
      category: "fact",
      scope: "global",
      body: "Body A",
    });
    const contentB = buildMemoryContent({
      name: "B",
      summary: "SB",
      category: "fact",
      scope: "global",
      body: "Body B",
    });
    const contentC = buildMemoryContent({
      name: "C",
      summary: "SC",
      category: "fact",
      scope: "global",
      body: "Body C",
    });

    cache.set("target-1", "notes/a.md", "rev-a1", contentA);
    cache.set("target-1", "notes/b.md", "rev-b1", contentB);

    // Hit A to promote it to most-recently-used.
    const hitA = cache.get("target-1", "notes/a.md", "rev-a1");
    assert.equal(hitA?.body, memoryBody(contentA));
    assert.equal(hitA?.body, "Body A");

    // Different target or revision must miss.
    assert.equal(cache.get("target-2", "notes/a.md", "rev-a1"), null);
    assert.equal(cache.get("target-1", "notes/a.md", "rev-stale"), null);
    // Mismatched revision evicts stale entry; re-insert A to test LRU eviction of B.
    cache.set("target-1", "notes/a.md", "rev-a2", contentA);
    cache.set("target-1", "notes/c.md", "rev-c1", contentC);

    assert.equal(cache.get("target-1", "notes/b.md", "rev-b1"), null);
    assert.equal(cache.get("target-1", "notes/a.md", "rev-a2")?.body, "Body A");
    assert.equal(cache.get("target-1", "notes/c.md", "rev-c1")?.body, "Body C");

    cache.delete("target-1", "notes/c.md");
    assert.equal(cache.get("target-1", "notes/c.md", "rev-c1"), null);
  });
});
