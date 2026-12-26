package com.arloor.tuka.feature.agent

import androidx.compose.ui.graphics.Color
import com.arloor.tuka.core.agent.AgentPart
import com.arloor.tuka.core.agent.AsyncTaskView
import kotlinx.serialization.json.Json
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ToolDetailAndAnsiTest {
    private val json = Json { ignoreUnknownKeys = true }

    @Test
    fun ansiStripAndParseHandlesSgrOscAndCarriageReturns() {
        val raw = "\u001B[1;32mPASS\u001B[0m \u001B]0;title\u0007ok\r\nstep 1\rstep 2"
        assertTrue(hasAnsi(raw))
        assertEquals("PASS ok\nstep 2", stripAnsi(raw))

        val styled = parseAnsiAnnotatedString(raw, isDark = true, defaultColor = Color.White)
        assertEquals("PASS ok\nstep 2", styled.text)
        assertTrue(styled.spanStyles.isNotEmpty())
        assertEquals(0, styled.spanStyles.first().start)
        assertEquals(4, styled.spanStyles.first().end)
    }

    @Test
    fun activityLabelsAndPreviewsCoverAsyncAndPatchTools() {
        assertEquals("等待后台任务", activityToolLabel("await_task"))
        assertEquals("停止后台任务", activityToolLabel("cancel_task"))
        assertEquals("应用补丁", activityToolLabel("apply_patch"))
        assertEquals("读取任务输出", activityToolLabel("task_output"))

        val awaitExec = ToolExecution(
            call = AgentPart(
                type = "tool_call",
                name = "await_task",
                callId = "c1",
                args = json.parseToJsonElement(
                    """{"task_ids":["9f4cac88-8172-48a8-8356-563380d94b4a"],"wait_for":"any","timeout_seconds":1}""",
                ),
            ),
            result = AgentPart(
                type = "tool_result",
                name = "await_task",
                callId = "c1",
                result = json.parseToJsonElement(
                    """{"timed_out":true,"tasks":[{"task_id":"9f4cac88-8172-48a8-8356-563380d94b4a","tool":"shell","status":"running","elapsed_ms":79000,"stdout_bytes":251}]}""",
                ),
            ),
            callLocation = null,
            resultLocation = null,
        )
        assertEquals("#9f4cac · 任意完成 · 超时 1s · 等待超时", toolCallPreview(awaitExec))

        val known = mapOf(
            "9f4cac88-8172-48a8-8356-563380d94b4a" to AsyncTaskView(
                taskId = "9f4cac88-8172-48a8-8356-563380d94b4a",
                sessionId = "s1",
                tool = "shell",
                status = "running",
                revision = 2,
                command = "python3 scripts/test-desktop.py regression --suite unit",
            ),
        )
        val rows = parseAwaitTaskRows(awaitExec, running = false, knownTasks = known)
        assertEquals(1, rows.size)
        assertEquals("python3 scripts/test-desktop.py regression --suite unit", rows[0].title)
        assertTrue(rows[0].isShell)
        assertTrue(rows[0].metaLine.contains("耗时 1m 19s"))
        assertTrue(rows[0].metaLine.contains("out 251B"))
    }

    @Test
    fun simpleLineDiffAndApplyPatchParsingComputeCounts() {
        val (lines, added, removed) = computeSimpleLineDiff("a\nb\nc", "a\nB\nC\nc")
        assertEquals(2, added)
        assertEquals(1, removed)
        assertTrue(lines.any { it.kind == DiffLineKind.Removed && it.text == "- b" })
        assertTrue(lines.any { it.kind == DiffLineKind.Added && it.text == "+ B" })

        val patch = """
            *** Begin Patch
            *** Update File: daemon/main.go
            @@ -1,2 +1,3 @@
             package main
            -func old() {}
            +func newFn() {}
            +func extra() {}
            *** End Patch
        """.trimIndent()
        val parsed = parseApplyPatchFiles(patch)
        assertEquals(1, parsed.size)
        assertEquals("编辑", parsed[0].op)
        assertEquals("daemon/main.go", parsed[0].displayPath)
        assertEquals(2, parsed[0].added)
        assertEquals(1, parsed[0].removed)
    }

    @Test
    fun subagentViewExtractsModelFormattedUsageAndCompaction() {
        val result = json.parseToJsonElement(
            """
            {
              "model": "gemini-4-helium",
              "steps": 59,
              "changed_files": ["a.go", "b.go", "c.go", "d.go"],
              "usage": {
                "inputTokens": 1000000,
                "outputTokens": 6500,
                "thinkingTokens": 6100,
                "cachedTokens": 900000,
                "totalTokens": 1012600
              },
              "compaction": {
                "status": "completed",
                "count": 1,
                "budgetBefore": 120000,
                "budgetAfter": 18000
              },
              "step_records": [
                {"step": 59, "action": "Read /Users/arloor/tuka/daemon/internal/computeragent/subagent.go"}
              ]
            }
            """.trimIndent(),
        )
        val exec = ToolExecution(
            call = AgentPart(
                type = "tool_call",
                name = "coding_agent",
                callId = "c1",
                args = json.parseToJsonElement("""{"task":"继续迁移测试文件"}"""),
            ),
            result = AgentPart(type = "tool_result", name = "coding_agent", callId = "c1", result = result),
            callLocation = null,
            resultLocation = null,
        )
        val view = buildSubagentExecutionView(exec, liveSteps = null, sessionRunning = false)
        assertEquals("gemini-4-helium", view.model)
        assertEquals(4, view.changedFiles.size)
        assertNotNull(view.usageSummary)
        assertTrue(view.usageSummary!!.contains("↑ 1.00M"))
        assertTrue(view.usageSummary!!.contains("↓ 6.5k"))
        assertEquals(90, view.cacheHitPercent)
        assertEquals("已压缩 1 次 · 120k→18k", view.compactionLabel)
        assertFalse(view.compactionIsError)
        assertEquals("Read /Users/arloor/tuka/daemon/internal/computeragent/subagent.go", view.codingStepPreview)
    }

    @Test
    fun thinkingPreviewStripsMarkdownMarkers() {
        assertEquals("Inspecting parent async Current", thinkingPreviewLine("\n**Inspecting parent async Current**\nsecond line"))
        assertEquals("", thinkingPreviewLine("   \n  "))
    }

    @Test
    fun incrementalAnsiChunkerPreservesCrossChunkColorAndReusesCommittedChunks() {
        val chunker = IncrementalAnsiLogChunker(linesPerChunk = 2, isDark = true, defaultColor = Color.White)
        val initial = "\u001B[32mline1\nline2\nline3\u001B[0m"
        val first = chunker.update(initial)
        assertEquals(2, first.size)
        assertEquals("line1\nline2", first[0].text.text)
        assertEquals("line3", first[1].text.text)
        // Green SGR carried across chunk boundary into chunk 1
        assertTrue(first[1].text.spanStyles.isNotEmpty())

        // Appending more output must reuse chunk 0 by identity without reparsing it
        val appended = "$initial\nline4\nline5"
        val second = chunker.update(appended)
        assertEquals(3, second.size)
        assertTrue(first[0] === second[0])
        assertEquals("line5", second[2].text.text)
    }

    @Test
    fun quickPreviewsMatchPatchAndEditWithoutFullDiff() {
        val patch = """
            *** Begin Patch
            *** Update File: daemon/internal/api/server.go
            @@ -1,2 +1,3 @@
            -old
            +new1
            +new2
            *** Add File: daemon/internal/api/extra.go
            +package api
            *** End Patch
        """.trimIndent()
        assertEquals("server.go 等 2 个文件 (+3 -1)", quickApplyPatchPreview(patch))
        assertEquals("server.go (+2 -1)", quickEditPreview("daemon/internal/api/server.go", "a\nb\nc", "a\nB\nC\nc"))
    }
}
