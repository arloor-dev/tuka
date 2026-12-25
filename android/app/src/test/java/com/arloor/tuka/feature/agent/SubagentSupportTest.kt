package com.arloor.tuka.feature.agent

import com.arloor.tuka.core.agent.AgentPart
import kotlinx.serialization.json.Json
import org.commonmark.parser.Parser
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class SubagentSupportTest {
    private val json = Json { ignoreUnknownKeys = true }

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
