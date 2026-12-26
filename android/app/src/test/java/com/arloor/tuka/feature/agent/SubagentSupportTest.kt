package com.arloor.tuka.feature.agent

import com.arloor.tuka.core.agent.AgentEvent
import com.arloor.tuka.core.agent.AgentPart
import kotlinx.serialization.json.Json
import org.commonmark.parser.Parser
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SubagentSupportTest {
    private val json = Json { ignoreUnknownKeys = true }

    @Test
    fun codingCommandAndChildSessionStayDistinctFromTaskId() {
        assertEquals("编码子代理", parseWorkCommand("/coding")?.label)
        assertEquals("修复\n验证", parseWorkCommand("/coding 修复\n验证")?.body)
        assertNull(parseWorkCommand("/codingExtra"))
        assertEquals("编码任务", activityToolLabel("coding_agent"))
        assertTrue(isSubagentToolName("coding_agent"))
        val call = AgentPart(type = "tool_call", name = "coding_agent", callId = "C")
        val events = listOf(AgentEvent(id = "E", invocationId = "I", parts = listOf(call)))
        val progress = mapOf(SubagentProgressKey("S", "I", "C") to CodingProgress("child", action = "queued"))
        val index = buildToolExecutionIndex(events, codingProgress = progress, sessionId = "S")
        val execution = index.byCallLocation.values.single()
        val queued = buildSubagentExecutionView(execution, null, true)
        assertEquals("child", queued.subagentSessionId)
        assertEquals("排队中", queued.statusLabel)
        assertNull(queued.activeBackgroundTaskId)
        val receipt = json.parseToJsonElement(
            """{"background":true,"completed":false,"subagent_session_id":"child","task_id":"task","revision":1}"""
        )
        val result = AgentPart(type = "tool_result", name = "coding_agent", callId = "C", result = receipt)
        val running = buildSubagentExecutionView(execution.copy(result = result), null, false)
        assertEquals("task", running.activeBackgroundTaskId)
        assertEquals("child", running.subagentSessionId)
        val finished = applySubagentTaskUpdateToEvents(
            listOf(events.single().copy(parts = listOf(call, result))), "I", "C", "task", "succeeded", true,
            json.parseToJsonElement("""{"completed":true,"changed_files":["a","b"],"revision":2}"""), 2,
        )
        val done = buildSubagentExecutionView(buildToolExecutionIndex(finished).byCallLocation.values.single(), null, false)
        assertEquals("child", done.subagentSessionId)
        assertNull(done.activeBackgroundTaskId)
        assertEquals(listOf("修改 2 个文件"), done.codingDetails)
    }

    @Test
    fun backgroundReceiptsAcceptBothFormats() {
        for (result in listOf(
            """{"task_id":"t","background":true,"completed":false}""",
            """{"task_id":"t","notification":"automatic"}""",
        )) {
            assertEquals("t", backgroundTaskId(json.parseToJsonElement(result)))
        }
        assertEquals(null, backgroundTaskId(json.parseToJsonElement("""{"task_id":"t","background":true,"completed":true}""")))
        assertEquals(null, backgroundTaskId(json.parseToJsonElement("""{"task_id":"t","background":true}""")))
    }

    @Test
    fun backgroundSubagentStaysInRunningViewAndUpdatesInPlace() {
        val events = listOf(
            AgentEvent(
                id = "e1",
                invocationId = "inv-1",
                author = "assistant",
                parts = listOf(
                    AgentPart(
                        type = "tool_call",
                        name = "browser_agent",
                        callId = "c1",
                        args = json.parseToJsonElement("""{"task":"speedtest"}"""),
                    ),
                ),
            ),
            AgentEvent(
                id = "e2",
                invocationId = "inv-1",
                author = "assistant",
                parts = listOf(
                    AgentPart(
                        type = "tool_result",
                        name = "browser_agent",
                        callId = "c1",
                        result = json.parseToJsonElement(
                            """{"task_id":"abc1234","background":true,"completed":false,"status":"running","step":5,"action":"wait"}""",
                        ),
                    ),
                ),
            ),
        )
        assertEquals(setOf("abc1234"), activeBackgroundSubagentIds(events))
        val activeExec = ToolExecution(
            call = events[0].parts[0],
            result = events[1].parts[0],
            callLocation = ToolPartLocation(0, 0),
            resultLocation = ToolPartLocation(1, 0),
            invocationId = "inv-1",
        )
        val activeView = buildSubagentExecutionView(activeExec, null, sessionRunning = false, taskLabels = mapOf("abc1234" to "后台运行"))
        assertEquals(SubagentStatus.RUNNING, activeView.status)
        assertEquals("运行中", activeView.statusLabel)
        assertNull(activeView.summary)
        assertEquals("abc1234", activeView.activeBackgroundTaskId)
        assertEquals(5, activeView.stepsCount)

        val snapshot = json.parseToJsonElement(
            """{"task_id":"abc1234","background":true,"completed":false,"status":"running","revision":4,"steps":5,"step_records":[{"step":5,"action":"click"}]}""",
        )
        val repaired = applySubagentTaskUpdateToEvents(events, "inv-1", "c1", "abc1234", "running", false, snapshot, 4)
        val stale = SubagentTaskUpdate("inv-1", "c1", "abc1234", "queued", false, revision = 1)
        val index = buildToolExecutionIndex(repaired, emptyList(), recordSubagentTaskUpdate(emptyMap(), stale))
        val view = buildSubagentExecutionView(index.byCallLocation.getValue(ToolPartLocation(0, 0)), mapOf(2 to SubagentStep(2, "open")), false)
        assertEquals("运行中", view.statusLabel)
        assertEquals("第 05 步 · click", view.latestStepLabel)
        val older = json.parseToJsonElement("""{"steps":2}""")
        assertEquals(repaired, applySubagentTaskUpdateToEvents(repaired, "inv-1", "c1", "abc1234", "running", false, older, 4))
        val expired = applySubagentTaskUpdateToEvents(events, null, "", "abc1234", "expired", true, null)
        assertEquals("记录已过期", buildSubagentExecutionView(activeExec.copy(result = expired[1].parts[0]), null, false).statusLabel)

        val cancelling = applySubagentTaskUpdateToEvents(
            events = events,
            invocationId = "inv-1",
            callId = "c1",
            taskId = "abc1234",
            status = "cancelling",
            completed = false,
            result = null,
        )
        val cancellingView = buildSubagentExecutionView(
            activeExec.copy(result = cancelling[1].parts[0]),
            null,
            sessionRunning = false,
        )
        assertEquals(SubagentStatus.RUNNING, cancellingView.status)
        assertEquals("正在停止", cancellingView.statusLabel)
        assertNull(cancellingView.summary)

        val finished = applySubagentTaskUpdateToEvents(
            events = cancelling,
            invocationId = "inv-1",
            callId = "c1",
            taskId = "abc1234",
            status = "succeeded",
            completed = true,
            result = json.parseToJsonElement(
                """{"task_id":"abc1234","background":true,"completed":true,"status":"succeeded","summary":"测速完成：500 Mbps","steps":12}""",
            ),
        )
        assertTrue(activeBackgroundSubagentIds(finished).isEmpty())
        val finishedView = buildSubagentExecutionView(
            activeExec.copy(result = finished[1].parts[0]),
            null,
            sessionRunning = false,
        )
        assertEquals(SubagentStatus.COMPLETED, finishedView.status)
        assertEquals("已完成", finishedView.statusLabel)
        assertEquals("测速完成：500 Mbps", finishedView.summary)
        assertEquals(12, finishedView.stepsCount)
        assertNull(finishedView.activeBackgroundTaskId)

        // Out-of-order: terminal update arrives BEFORE the tool_result receipt.
        var cache = recordSubagentTaskUpdate(
            emptyMap(),
            SubagentTaskUpdate(
                invocationId = "inv-1",
                callId = "c1",
                taskId = "abc1234",
                status = "succeeded",
                completed = true,
                result = json.parseToJsonElement(
                    """{"task_id":"abc1234","background":true,"completed":true,"status":"succeeded","summary":"乱序到达的最终摘要","steps":9}""",
                ),
            ),
        )
        // Late non-terminal update must not revert completion.
        cache = recordSubagentTaskUpdate(
            cache,
            SubagentTaskUpdate(
                invocationId = "inv-1",
                callId = "c1",
                taskId = "abc1234",
                status = "running",
                completed = false,
            ),
        )
        val beforeReceipt = buildToolExecutionIndex(listOf(events[0]), emptyList(), cache)
        val beforeReceiptView = buildSubagentExecutionView(
            beforeReceipt.byCallLocation[ToolPartLocation(0, 0)]!!,
            null,
            sessionRunning = true,
        )
        assertEquals(SubagentStatus.COMPLETED, beforeReceiptView.status)
        assertEquals("乱序到达的最终摘要", beforeReceiptView.summary)

        val afterLateReceipt = buildToolExecutionIndex(events, emptyList(), cache)
        val afterLateReceiptView = buildSubagentExecutionView(
            afterLateReceipt.byCallLocation[ToolPartLocation(0, 0)]!!,
            null,
            sessionRunning = false,
        )
        assertEquals(SubagentStatus.COMPLETED, afterLateReceiptView.status)
        assertEquals("乱序到达的最终摘要", afterLateReceiptView.summary)
        assertTrue(activeBackgroundSubagentIds(events, cache).isEmpty())

        // Cancelled tasks with run_stopped / permission_revoked must show 已停止.
        for (reason in listOf("run_stopped", "permission_revoked", "daemon_restarted")) {
            val view = buildSubagentExecutionView(
                activeExec.copy(
                    result = AgentPart(
                        type = "tool_result",
                        name = "browser_agent",
                        callId = "c1",
                        result = json.parseToJsonElement(
                            """{"task_id":"t-stop","background":true,"completed":true,"status":"cancelled","stop_reason":"$reason"}""",
                        ),
                    ),
                ),
                null,
                sessionRunning = false,
            )
            assertEquals("expected INTERRUPTED for $reason", SubagentStatus.INTERRUPTED, view.status)
            assertEquals("已停止", view.statusLabel)
        }
    }

    @Test
    fun recordProgressPreservesScreenshotStepOnCrop() {
        var steps = emptyMap<Int, SubagentStep>()
        steps = recordSubagentProgressStep(steps, 1, "open https://www.xiaohongshu.com/")
        steps = recordSubagentProgressStep(steps, 2, "screenshot")
        steps = recordSubagentProgressStep(
            steps,
            2,
            "screenshot",
            "C:\\Users\\arloor\\AppData\\Roaming\\tuka\\browser-runs\\s1\\r1\\screenshots\\shot-2.png",
        )
        steps = recordSubagentProgressStep(
            steps,
            2,
            "crop_screenshot",
            "C:\\Users\\arloor\\AppData\\Roaming\\tuka\\browser-runs\\s1\\r1\\screenshots\\crop-2.png",
        )

        assertEquals(2, steps.size)
        assertEquals("screenshot", steps[2]?.action)
        assertEquals(
            "C:\\Users\\arloor\\AppData\\Roaming\\tuka\\browser-runs\\s1\\r1\\screenshots\\shot-2.png",
            steps[2]?.screenshotPath,
        )
    }

    @Test
    fun resolveStepsMergesPersistedRecordsDetailsAndLiveSteps() {
        val live = mapOf(
            1 to SubagentStep(1, "open"),
            4 to SubagentStep(4, "screenshot", "C:/runs/browser-runs/s1/r1/screenshots/shot-4.png"),
        )
        val result = json.parseToJsonElement(
            """
            {
              "browser": "edge",
              "profile": "Default",
              "mode": "extension_bridge",
              "tab_group": "小红书首页",
              "page_title": "小红书 - 你的生活兴趣社区",
              "current_url": "https://www.xiaohongshu.com/explore",
              "steps": 4,
              "summary": "小红书首页已打开并完成截图。",
              "step_records": [
                { "step": 2, "action": "screenshot", "screenshot_path": "C:\\runs\\browser-runs\\s1\\r1\\screenshots\\shot-2.png" },
                { "step": 3, "action": "screenshot" }
              ],
              "screenshot_details": [
                { "step": 3, "kind": "screenshot", "path": "C:\\runs\\browser-runs\\s1\\r1\\screenshots\\shot-3.png" },
                { "step": 3, "kind": "crop", "path": "C:\\runs\\browser-runs\\s1\\r1\\screenshots\\crop-3.png" }
              ],
              "screenshots": [
                "C:\\runs\\browser-runs\\s1\\r1\\screenshots\\shot-2.png",
                "C:\\runs\\browser-runs\\s1\\r1\\screenshots\\shot-3.png",
                "C:\\runs\\browser-runs\\s1\\r1\\screenshots\\crop-3.png"
              ]
            }
            """.trimIndent(),
        )
        val resolved = resolveSubagentSteps(live, result)
        assertEquals(listOf(1, 2, 3, 4), resolved.map { it.step })
        assertEquals("C:\\runs\\browser-runs\\s1\\r1\\screenshots\\shot-2.png", resolved[1].screenshotPath)
        assertEquals("C:\\runs\\browser-runs\\s1\\r1\\screenshots\\shot-3.png", resolved[2].screenshotPath)
        assertEquals("C:/runs/browser-runs/s1/r1/screenshots/shot-4.png", resolved[3].screenshotPath)

        val exec = ToolExecution(
            call = AgentPart(
                type = "tool_call",
                name = "browser_agent",
                callId = "call-1",
                args = json.parseToJsonElement("""{"task":"打开小红书首页并截图"}"""),
            ),
            result = AgentPart(
                type = "tool_result",
                name = "browser_agent",
                callId = "call-1",
                result = result,
            ),
            callLocation = ToolPartLocation(0, 0),
            resultLocation = ToolPartLocation(1, 0),
            invocationId = "inv-1",
        )
        val view = buildSubagentExecutionView(exec, live, sessionRunning = false)
        assertEquals("浏览器子代理", view.title)
        assertEquals(SubagentStatus.COMPLETED, view.status)
        assertEquals(4, view.stepsCount)
        assertEquals(1, view.remainingScreenshots.size)
        assertEquals("C:\\runs\\browser-runs\\s1\\r1\\screenshots\\crop-3.png", view.remainingScreenshots.single())
        assertEquals(4, view.totalScreenshotCount)
    }

    @Test
    fun extractsSubagentScreenshotPathsFromReplyAndDeduplicatesMarkdownImages() {
        val winPath = """C:\Users\arloor\AppData\Roaming\tuka\browser-runs\a996ab8c\0d04d57a\screenshots\shot-4.png"""
        val md = """
            - 页面标题：小红书 - 你的生活兴趣社区
            - 最终地址：`https://www.xiaohongshu.com/explore`（从首页自动跳转到探索页）
            - 截图：`$winPath`
        """.trimIndent()
        val extracted = extractSubagentScreenshotPathsFromText(md)
        assertEquals(listOf(winPath), extracted)
        assertFalse(isSubagentScreenshotPath("""C:\Users\arloor\AppData\Roaming\tuka\browser-runs\a996ab8c\0d04d57a\events.jsonl"""))

        val parser = Parser.builder().build()
        val blocks = markdownNodeBlocks(parser.parse(md))
        assertEquals(1, blocks.size)
        assertEquals(1, blocks[0].images.size)
        assertEquals(winPath, blocks[0].images[0].source)
        assertTrue(blocks[0].hasText)

        // Also ensure adjacent URL without spaces does not corrupt extraction.
        val cramped = "最终地址：https://www.xiaohongshu.com/explore（从首页跳转）截图：$winPath"
        assertEquals(listOf(winPath), extractSubagentScreenshotPathsFromText(cramped))

        // When already embedded as Markdown image, should not duplicate.
        val mdWithImage = """
            ![小红书首页](C:/Users/arloor/AppData/Roaming/tuka/browser-runs/a996ab8c/0d04d57a/screenshots/shot-4.png)
            路径：`$winPath`
        """.trimIndent()
        val dedupBlocks = markdownNodeBlocks(parser.parse(mdWithImage))
        assertEquals(1, dedupBlocks.size)
        assertEquals(1, dedupBlocks[0].images.size)
    }

    @Test
    fun clampedAspectHeightNeverExceedsMaxForTallScreenshots() {
        // Long vertical full-page screenshot (e.g. 720x4800, ratio = 0.15) at 900px width
        assertEquals(
            660,
            computeClampedAspectHeightPx(
                widthPx = 900,
                aspectRatio = 0.15f,
                minHeightPx = 300,
                maxHeightPx = 660,
            ),
        )
        // Normal 16:9 screenshot keeps proportional height within [300, 660]
        assertEquals(
            506,
            computeClampedAspectHeightPx(
                widthPx = 900,
                aspectRatio = 16f / 9f,
                minHeightPx = 300,
                maxHeightPx = 660,
            ),
        )
        // Ultra-wide image respects minimum height
        assertEquals(
            300,
            computeClampedAspectHeightPx(
                widthPx = 900,
                aspectRatio = 6f,
                minHeightPx = 300,
                maxHeightPx = 660,
            ),
        )
        // Degenerate aspect ratios remain safe and never overflow
        assertEquals(
            660,
            computeClampedAspectHeightPx(
                widthPx = 900,
                aspectRatio = 1e-20f,
                minHeightPx = 300,
                maxHeightPx = 660,
            ),
        )
        assertEquals(
            300,
            computeClampedAspectHeightPx(
                widthPx = 900,
                aspectRatio = Float.NaN,
                minHeightPx = 300,
                maxHeightPx = 660,
            ),
        )
    }
}
