package com.arloor.tuka.feature.agent

import com.arloor.tuka.core.agent.AgentCacheAnomaly
import com.arloor.tuka.core.agent.AgentCompatibilityNotice
import com.arloor.tuka.core.agent.AgentEarlyToolResult
import com.arloor.tuka.core.agent.AgentEvent
import com.arloor.tuka.core.agent.AgentPart
import com.arloor.tuka.core.agent.AgentUsage
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AgentTimelineTest {
    @Test
    fun mcpPreviewUsesResultBeforeCall() {
        val result = AgentPart(type = "tool_result", name = "mcp_call", result = buildJsonObject {
            put("server", JsonPrimitive("github"))
            put("name", JsonPrimitive("list_issues\r\n"))
            put("error_code", JsonPrimitive("outcome_unknown"))
        })
        val execution = ToolExecution(null, result, null, null)
        assertEquals("结果未知 · github · list_issues", toolCallPreview(execution))
        assertTrue(toolCallPreview(execution, maxChars = 20).startsWith("结果未知 · "))
        assertTrue(toolExecutionOutcomeUnknown(execution))

        val warnResult = AgentPart(type = "tool_result", name = "mcp_search", result = buildJsonObject {
            put("warnings", kotlinx.serialization.json.buildJsonArray { add(JsonPrimitive("docs 连接失败")) })
        })
        assertTrue(toolExecutionHasWarnings(ToolExecution(null, warnResult, null, null)))
        assertEquals("查看 MCP 服务", activityToolLabel("mcp_search", ToolExecution(AgentPart(type = "tool_call", name = "mcp_search"), null, null, null)))
    }

    @Test
    fun workCardsTrackPlanVersionsAndIndependentTodos() {
        fun plan(id: String, revision: Int?) = AgentEvent(invocationId = "turn", parts = listOf(
                AgentPart(type = "tool_call", name = "write_artifact", callId = "$id-$revision", args = buildJsonObject {
                    put("type", JsonPrimitive("implementation_plan"))
                    put("title", JsonPrimitive("Plan"))
                    put("content", JsonPrimitive("plan $revision"))
                }),
                AgentPart(type = "tool_result", name = "write_artifact", callId = "$id-$revision", result = buildJsonObject {
                    put("artifact_id", JsonPrimitive(id))
                    put("file_path", JsonPrimitive("/测试 files/v$revision.md"))
                    if (revision != null) put("revision", JsonPrimitive(revision))
                }),
            ))
        val replay = listOf(plan("A", 0), plan("A", 1), plan("A", 3), plan("B", 0), plan("missing", null))
        val restored = workCards(replay, buildToolExecutionIndex(replay))
        assertEquals(listOf(0, 3, 1, 0), restored.map { it.revision })
        assertEquals(listOf("B", "A", "A", "A"), restored.map { it.artifactId })
        assertEquals(listOf(WorkStatus.Current, WorkStatus.Current, WorkStatus.Historical, WorkStatus.Historical), restored.map { it.status })
        val events = (1..2).map { plan("doc-1", it) }
        val cards = workCards(events, buildToolExecutionIndex(events))
        assertEquals(listOf("/测试 files/v2.md", "/测试 files/v1.md"), cards.map { it.path })
        assertEquals(listOf("plan 2", "plan 1"), cards.map { it.markdown })
        assertEquals(listOf(WorkStatus.Current, WorkStatus.Historical), cards.map { it.status })

        fun checklist(status: String) = AgentEvent(invocationId = "turn", parts = listOf(
            AgentPart(type = "tool_call", name = "update_todos", callId = "todos", args = buildJsonObject {
                put("todos", buildJsonArray {
                    add(buildJsonObject {
                        put("id", JsonPrimitive("1"))
                        put("content", JsonPrimitive("验证"))
                        put("status", JsonPrimitive(status))
                    })
                })
            }),
            AgentPart(type = "tool_result", name = "update_todos", callId = "todos", result = buildJsonObject {
                put("count", JsonPrimitive(1))
                put("completed", JsonPrimitive(if (status == "completed") 1 else 0))
                put("active", JsonPrimitive(status != "completed" && status != "cancelled"))
            }),
        ))
        for (status in listOf("completed", "cancelled", "blocked")) {
            val history = listOf(checklist(status))
            val card = workCards(history, buildToolExecutionIndex(history)).single()
            assertEquals(status == "blocked", card.active)
            assertEquals(status == "completed", card.heading.contains("✓ 1 项已完成"))
        }
        val combined = events + checklist("pending")
        val combinedCards = workCards(combined, buildToolExecutionIndex(combined))
        assertEquals("todos", combinedCards.first().kind)
        assertTrue(combinedCards.first().active)
        assertEquals(WorkStatus.Current, combinedCards[1].status)
    }

    @Test
    fun artifactReadsShowTheRequestedDocumentType() {
        assertEquals("读取工作产物", activityToolLabel("read_artifact"))
        val planRead = ToolExecution(
            call = AgentPart(type = "tool_call", name = "read_artifact"),
            result = null,
            callLocation = null,
            resultLocation = null,
        )
        assertEquals("实施方案", toolCallPreview(planRead))
        val reportRead = planRead.copy(call = planRead.call?.copy(args = buildJsonObject {
            put("type", JsonPrimitive("walkthrough"))
        }))
        assertEquals("完工说明", toolCallPreview(reportRead))
    }

    @Test
    fun workCommandOnlyParsesPlanPrefix() {
        assertEquals("新需求", parseWorkCommand("/plan 新需求")?.body)
        assertEquals("进入 Plan 模式", parseWorkCommand("/plan")?.body)
        assertNull(parseWorkCommand("/approve 12345678-1234-1234-1234-123456789012"))
        assertNull(parseWorkCommand("/keep"))
    }

    @Test
    fun countsInterruptedToolResultsAsStopped() {
        for (reason in listOf("CANCELLED", "User_Steer", "human_takeover")) {
            val execution = ToolExecution(
                call = null,
                result = AgentPart(
                    type = "tool_result",
                    name = "browser_agent",
                    result = buildJsonObject {
                        put("stop_reason", JsonPrimitive(reason))
                        put("error", JsonPrimitive("Stopped by the user"))
                    },
                ),
                callLocation = null,
                resultLocation = null,
            )
            assertTrue(toolExecutionIsInterrupted(execution))
            assertFalse(toolExecutionHasError(execution))
            val summary = summarizeActivity(listOf(ActivityStep.ToolCall(reason, execution)), running = true)
            assertEquals(1, summary.stopped)
            assertEquals(
                SubagentStatus.INTERRUPTED,
                buildSubagentExecutionView(execution, liveSteps = null, sessionRunning = true).status,
            )
        }
    }

    @Test
    fun collapsesConsecutiveThinkingAndToolCallsAcrossTurnsAndAggregatesUsage() {
        val events = listOf(
            AgentEvent(
                id = "u1",
                author = "user",
                parts = listOf(AgentPart(type = "text", text = "检查 GCP 流量和费用")),
            ),
            AgentEvent(
                id = "a1",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(
                    AgentPart(type = "thinking", text = "先查 SSH 配置"),
                    AgentPart(
                        type = "tool_call",
                        name = "shell",
                        callId = "c1",
                        args = buildJsonObject { put("command", JsonPrimitive("cat ~/.ssh/config")) },
                    ),
                    AgentPart(type = "text", text = "我先查一下本机配置。"),
                ),
                usage = AgentUsage(inputTokens = 15_000, outputTokens = 300, thinkingTokens = 200, cachedTokens = 1_000),
            ),
            AgentEvent(
                id = "r1",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(
                    AgentPart(
                        type = "tool_result",
                        name = "shell",
                        callId = "c1",
                        result = buildJsonObject { put("exit_code", JsonPrimitive(0)) },
                    ),
                ),
            ),
            AgentEvent(
                id = "a2",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(
                    AgentPart(type = "thinking", text = "连上 gcp 查 vnstat"),
                    AgentPart(
                        type = "tool_call",
                        name = "shell",
                        callId = "c2",
                        args = buildJsonObject { put("command", JsonPrimitive("ssh gcp vnstat -m")) },
                    ),
                ),
                usage = AgentUsage(inputTokens = 20_000, outputTokens = 120, thinkingTokens = 80, cachedTokens = 18_000),
            ),
            AgentEvent(
                id = "r2",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(
                    AgentPart(
                        type = "tool_result",
                        name = "shell",
                        callId = "c2",
                        result = buildJsonObject { put("exit_code", JsonPrimitive(0)) },
                    ),
                ),
            ),
            AgentEvent(
                id = "a3",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(
                    AgentPart(type = "thinking", text = "再查账单"),
                    AgentPart(
                        type = "tool_call",
                        name = "Read",
                        callId = "c3",
                        args = buildJsonObject { put("path", JsonPrimitive("billing.json")) },
                    ),
                ),
                usage = AgentUsage(inputTokens = 25_000, outputTokens = 180, thinkingTokens = 100, cachedTokens = 24_000),
            ),
            AgentEvent(
                id = "r3",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(
                    AgentPart(
                        type = "tool_result",
                        name = "Read",
                        callId = "c3",
                        result = buildJsonObject { put("content", JsonPrimitive("{}")) },
                    ),
                ),
            ),
            AgentEvent(
                id = "a4",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(
                    AgentPart(type = "thinking", text = "整理结论"),
                    AgentPart(type = "text", text = "本月流量 12 GiB，费用 \$1.20。"),
                ),
                usage = AgentUsage(inputTokens = 30_000, outputTokens = 400, thinkingTokens = 120, cachedTokens = 28_000),
            ),
        )

        val index = buildToolExecutionIndex(events)
        val timeline = buildAgentTimeline(events, index, running = false)

        // Expected: User -> Activity(a1) -> Assistant(a1) -> Activity(a2+a3+a4 thinking) -> Assistant(a4 with last-call usage)
        assertEquals(5, timeline.size)
        assertTrue(timeline[0] is AgentTimelineItem.UserMessage)

        val firstActivity = timeline[1] as AgentTimelineItem.ActivityGroup
        assertEquals("activity:a1", firstActivity.key)
        assertTrue(firstActivity.isFirstInAssistantTurn)
        assertEquals("执行命令 1 次 · 思考 1 段", summarizeActivity(firstActivity.steps, running = false).description)

        val firstProse = timeline[2] as AgentTimelineItem.AssistantMessage
        assertNull(firstProse.aggregatedUsage)
        assertEquals(false, firstProse.isFirstInAssistantTurn)

        val secondActivity = timeline[3] as AgentTimelineItem.ActivityGroup
        assertEquals("activity:a2", secondActivity.key)
        assertEquals(false, secondActivity.isFirstInAssistantTurn)
        val summary2 = summarizeActivity(secondActivity.steps, running = false)
        assertEquals("执行命令 1 次 · 读取文件 1 次 · 思考 3 段", summary2.description)
        assertEquals(0, summary2.stopped)

        val finalProse = timeline[4] as AgentTimelineItem.AssistantMessage
        assertNotNull(finalProse.aggregatedUsage)
        assertEquals(30_000, finalProse.aggregatedUsage?.reported?.inputTokens)
        assertEquals(400, finalProse.aggregatedUsage?.reported?.outputTokens)
        assertEquals(120, finalProse.aggregatedUsage?.reported?.thinkingTokens)
        assertEquals(28_000, finalProse.aggregatedUsage?.reported?.cachedTokens)
    }

    @Test
    fun pureThinkingWithoutToolsEmitsThinkingGroup() {
        val events = listOf(
            AgentEvent(id = "u1", author = "user", parts = listOf(AgentPart(type = "text", text = "你好"))),
            AgentEvent(
                id = "a1",
                author = "assistant",
                parts = listOf(
                    AgentPart(type = "thinking", text = "简单打招呼"),
                    AgentPart(type = "text", text = "你好！有什么可以帮你的？"),
                ),
                usage = AgentUsage(inputTokens = 100, outputTokens = 20, thinkingTokens = 10, cachedTokens = 0),
            ),
        )
        val timeline = buildAgentTimeline(events, buildToolExecutionIndex(events), running = false)
        assertEquals(3, timeline.size)
        assertTrue(timeline[0] is AgentTimelineItem.UserMessage)
        val thinking = timeline[1] as AgentTimelineItem.ThinkingGroup
        assertEquals("thinking:a1", thinking.key)
        assertEquals(1, thinking.thoughts.size)
        val msg = timeline[2] as AgentTimelineItem.AssistantMessage
        assertEquals(100, msg.aggregatedUsage?.reported?.inputTokens)
    }

    @Test
    fun activeRunningTailActivityShowsLivePreviewAndHidesUsageUntilStopped() {
        val events = listOf(
            AgentEvent(id = "u1", author = "user", parts = listOf(AgentPart(type = "text", text = "跑命令"))),
            AgentEvent(
                id = "a1",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(
                    AgentPart(type = "thinking", text = "准备执行"),
                    AgentPart(
                        type = "tool_call",
                        name = "shell",
                        callId = "c1",
                        args = buildJsonObject {
                            put(
                                "command",
                                JsonPrimitive("\$ErrorActionPreference='Stop'; ssh gcp 'vnstat -m'"),
                            )
                        },
                    ),
                ),
                usage = AgentUsage(inputTokens = 10_000, outputTokens = 50, thinkingTokens = 30, cachedTokens = 9_000),
            ),
        )
        val index = buildToolExecutionIndex(events)

        val runningTimeline = buildAgentTimeline(events, index, running = true)
        assertEquals(2, runningTimeline.size)
        val runningGroup = runningTimeline[1] as AgentTimelineItem.ActivityGroup
        assertNull(runningGroup.trailingUsage)
        val runningSummary = summarizeActivity(runningGroup.steps, running = true)
        assertEquals("正在执行命令 · ssh gcp 'vnstat -m'", runningSummary.activeTitle)

        val stoppedTimeline = buildAgentTimeline(events, index, running = false)
        val stoppedGroup = stoppedTimeline[1] as AgentTimelineItem.ActivityGroup
        assertEquals(10_000, stoppedGroup.trailingUsage?.reported?.inputTokens)
        val stoppedSummary = summarizeActivity(stoppedGroup.steps, running = false)
        assertNull(stoppedSummary.activeTitle)
        assertEquals(1, stoppedSummary.stopped)
    }

    @Test
    fun pendingToolWithProseInSameTailEventStaysRunningUntilSessionStops() {
        val events = listOf(
            AgentEvent(id = "u1", author = "user", parts = listOf(AgentPart(type = "text", text = "测速截图"))),
            AgentEvent(
                id = "a1",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(
                    AgentPart(type = "thinking", text = "先检查截图结果"),
                    AgentPart(
                        type = "tool_call",
                        name = "inspect_image",
                        callId = "img1",
                        args = buildJsonObject {
                            put("path", JsonPrimitive("shot-14.png"))
                        },
                    ),
                    AgentPart(type = "text", text = "测速已经跑完。我先核对截图上的数字，再把结果页给你。"),
                ),
            ),
        )
        val index = buildToolExecutionIndex(events)
        val timeline = buildAgentTimeline(events, index, running = true)

        assertEquals(3, timeline.size)
        val activity = timeline[1] as AgentTimelineItem.ActivityGroup
        assertEquals(false, activity.isTailGroup)
        assertTrue(activity.isInTailAssistantTurn)

        val liveSummary = summarizeActivity(activity.steps, running = activity.isInTailAssistantTurn)
        assertEquals(0, liveSummary.stopped)
        assertEquals("正在查看图片 · shot-14.png", liveSummary.activeTitle)

        val stoppedSummary = summarizeActivity(activity.steps, running = false)
        assertEquals(1, stoppedSummary.stopped)
        assertNull(stoppedSummary.activeTitle)
    }

    @Test
    fun historicalUnfinishedToolBeforeNextUserTurnRemainsStoppedWhileNewTurnRuns() {
        val events = listOf(
            AgentEvent(id = "u1", author = "user", parts = listOf(AgentPart(type = "text", text = "第一轮"))),
            AgentEvent(
                id = "a1",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(
                    AgentPart(
                        type = "tool_call",
                        name = "inspect_image",
                        callId = "old1",
                        args = buildJsonObject { put("path", JsonPrimitive("old.png")) },
                    ),
                ),
            ),
            AgentEvent(id = "u2", author = "user", parts = listOf(AgentPart(type = "text", text = "第二轮"))),
            AgentEvent(
                id = "a2",
                invocationId = "inv2",
                author = "assistant",
                parts = listOf(
                    AgentPart(
                        type = "tool_call",
                        name = "shell",
                        callId = "new1",
                        args = buildJsonObject { put("command", JsonPrimitive("echo hi")) },
                    ),
                ),
            ),
        )
        val timeline = buildAgentTimeline(events, buildToolExecutionIndex(events), running = true)

        val oldActivity = timeline[1] as AgentTimelineItem.ActivityGroup
        assertEquals(false, oldActivity.isTailGroup)
        assertEquals(false, oldActivity.isInTailAssistantTurn)
        assertEquals(1, summarizeActivity(oldActivity.steps, running = oldActivity.isInTailAssistantTurn).stopped)

        val newActivity = timeline[3] as AgentTimelineItem.ActivityGroup
        assertTrue(newActivity.isTailGroup)
        assertTrue(newActivity.isInTailAssistantTurn)
        assertEquals(0, summarizeActivity(newActivity.steps, running = newActivity.isInTailAssistantTurn).stopped)
    }

    @Test
    fun replyUsageUsesOnlyLastCallReadings() {
        val events = listOf(
            AgentEvent(
                id = "step1",
                author = "assistant",
                parts = listOf(AgentPart(type = "thinking", text = "step 1")),
                usage = AgentUsage(inputTokens = 100_000, outputTokens = 500, totalTokens = 100_500, estimatedInputTokens = 6_000, providerWindowTokens = 8_000),
            ),
            AgentEvent(
                id = "step2",
                author = "assistant",
                parts = listOf(AgentPart(type = "text", text = "done")),
                usage = AgentUsage(inputTokens = 80_000, outputTokens = 1_200, thinkingTokens = 300, cachedTokens = 40_000, totalTokens = 81_200, estimatedInputTokens = 7_000, providerWindowTokens = 9_000),
            ),
        )
        val timeline = buildAgentTimeline(events, buildToolExecutionIndex(events), running = false)
        val usage = (timeline.last() as AgentTimelineItem.AssistantMessage).aggregatedUsage
        assertEquals(80_000, usage?.reported?.inputTokens)
        assertEquals(7_000, usage?.reported?.estimatedInputTokens)
        assertEquals(9_000, usage?.reported?.providerWindowTokens)
        assertEquals(
            "↑ 80k · ↓ 1.2k · 思考 300 · 缓存 40k (50%)",
            formatUsageTokens(usage),
        )
    }

    @Test
    fun cacheHitRateReflectsOnlyLastCallAndLabelsEstimatedWhenHosted() {
        val hosted = AgentEvent(
            id = "search",
            author = "assistant",
            parts = listOf(AgentPart(type = "hosted_tool_status", name = "web_search", status = "completed")),
            usage = AgentUsage(inputTokens = 50_000, cachedTokens = 8_000, estimatedInputTokens = 5_000),
        )
        val plain = AgentEvent(
            id = "answer",
            author = "assistant",
            parts = listOf(AgentPart(type = "text", text = "Done")),
            usage = AgentUsage(inputTokens = 15_000, cachedTokens = 4_000, estimatedInputTokens = 10_000),
        )
        val plainLast = listOf(hosted, plain)
        val plainTimeline = buildAgentTimeline(plainLast, buildToolExecutionIndex(plainLast), running = false)
        val plainUsage = (plainTimeline.last() as AgentTimelineItem.AssistantMessage).aggregatedUsage
        assertEquals(15_000, plainUsage?.reported?.inputTokens)
        assertEquals(4_000, plainUsage?.reported?.cachedTokens)
        assertEquals(10_000, plainUsage?.reported?.estimatedInputTokens)
        assertEquals("↑ 15k · ↓ 0 · 缓存 4k (27%)", formatUsageTokens(plainUsage))

        val hostedLast = listOf(plain, hosted)
        val hostedTimeline = buildAgentTimeline(hostedLast, buildToolExecutionIndex(hostedLast), running = false)
        val hostedUsage = (hostedTimeline.last() as AgentTimelineItem.ActivityGroup).trailingUsage
        assertEquals(50_000, hostedUsage?.reported?.inputTokens)
        assertEquals(8_000, hostedUsage?.reported?.cachedTokens)
        assertEquals(5_000, hostedUsage?.reported?.estimatedInputTokens)
        assertEquals("↑ 50k · ↓ 0 · 缓存 8k (100% 预估)", formatUsageTokens(hostedUsage))
    }

    @Test
    fun cacheHitRateRequiresAHostedCallAndAnEstimateToLabelItEstimated() {
        val raw = AgentUsage(inputTokens = 50_000, cachedTokens = 8_000, estimatedInputTokens = 5_000)
        val plain = replyUsageFor(raw)
        val missingEstimate = replyUsageFor(raw.copy(estimatedInputTokens = 0), hasHostedTool = true)
        val cacheMiss = replyUsageFor(raw.copy(cachedTokens = 0), hasHostedTool = true)
        assertTrue(formatUsageTokens(plain)?.endsWith("缓存 8k (16%)") == true)
        assertTrue(formatUsageTokens(missingEstimate)?.endsWith("缓存 8k (16%)") == true)
        assertTrue(formatUsageTokens(cacheMiss)?.endsWith("缓存 0 (0% 预估)") == true)
    }

    @Test
    fun formatUsageTokensSupportsMillionsWithoutOverflow() {
        val formatted = formatUsageTokens(
            replyUsageFor(
                AgentUsage(
                    inputTokens = 25_000_000,
                    outputTokens = 12_500,
                    thinkingTokens = 3_000,
                    cachedTokens = 23_750_000,
                ),
            ),
        )
        assertEquals("↑ 25M · ↓ 12.5k · 思考 3k · 缓存 23.75M (95%)", formatted)
    }

    @Test
    fun buildFormattedUsageMetricsSeparatesCacheBadgeAndSummary() {
        val metrics = buildFormattedUsageMetrics(
            replyUsageFor(
                AgentUsage(
                    inputTokens = 37_600,
                    outputTokens = 283,
                    thinkingTokens = 60,
                    cachedTokens = 31_600,
                    totalTokens = 37_900,
                ),
            ),
        )
        assertNotNull(metrics)
        assertEquals("↑ 37.6k", metrics?.inputLabel)
        assertEquals("↓ 283", metrics?.outputLabel)
        assertEquals("思考 60", metrics?.thinkingLabel)
        assertEquals("缓存 31.6k", metrics?.cacheTokensLabel)
        assertEquals(84, metrics?.cacheHitPercent)
        assertEquals("84%", metrics?.cacheHitBadge)
        assertEquals("↑ 37.6k · ↓ 283 · 思考 60 · 缓存 31.6k (84%)", metrics?.summaryText)

        val estimated = buildFormattedUsageMetrics(
            replyUsageFor(
                AgentUsage(
                    inputTokens = 50_000,
                    cachedTokens = 8_000,
                    estimatedInputTokens = 5_000,
                ),
                hasHostedTool = true,
            ),
        )
        assertEquals(100, estimated?.cacheHitPercent)
        assertEquals("100% 预估", estimated?.cacheHitBadge)
        assertNull(estimated?.thinkingLabel)

        assertNull(buildFormattedUsageMetrics(replyUsageFor(AgentUsage(estimatedInputTokens = 5_000))))
        assertNull(buildFormattedUsageMetrics(replyUsageFor(AgentUsage(totalTokens = 500))))
    }

    @Test
    fun cacheAnomaliesAggregateAcrossMultiCallAssistantTurn() {
        val anomaly = AgentCacheAnomaly(
            code = "system_mutated",
            summary = "系统提示词发生变化（100B → 120B）",
        )
        val events = listOf(
            AgentEvent(id = "u1", author = "user", parts = listOf(AgentPart(type = "text", text = "查一下"))),
            AgentEvent(
                id = "a1",
                author = "assistant",
                parts = listOf(
                    AgentPart(type = "tool_call", callId = "c1", name = "Read"),
                    AgentPart(type = "tool_result", callId = "c1", name = "Read"),
                ),
                usage = AgentUsage(
                    inputTokens = 6_000,
                    outputTokens = 80,
                    cachedTokens = 0,
                    totalTokens = 6_080,
                    cacheAnomalies = listOf(anomaly),
                ),
            ),
            AgentEvent(
                id = "a2",
                author = "assistant",
                parts = listOf(AgentPart(type = "text", text = "完成")),
                usage = AgentUsage(
                    inputTokens = 6_500,
                    outputTokens = 100,
                    cachedTokens = 5_800,
                    totalTokens = 6_600,
                ),
            ),
        )
        val items = buildAgentTimeline(events, buildToolExecutionIndex(events), running = false)
        val reply = items.filterIsInstance<AgentTimelineItem.AssistantMessage>().single()
        assertEquals(listOf(anomaly), reply.aggregatedUsage?.cacheAnomalies)
        val metrics = buildFormattedUsageMetrics(reply.aggregatedUsage)
        assertEquals(listOf(anomaly), metrics?.cacheAnomalies)
        assertTrue(metrics?.summaryText?.contains("⚠ 缓存异常：系统提示词发生变化") == true)
    }

    @Test
    fun activityGroupsInheritTodosWithinReplyAndResetOnUserMessage() {
        val todoEvent = AgentEvent(
            id = "a1",
            invocationId = "inv1",
            author = "assistant",
            parts = listOf(
                AgentPart(
                    type = "tool_call",
                    name = "update_todos",
                    callId = "t1",
                    args = buildJsonObject {
                        put("todos", buildJsonArray {
                            add(buildJsonObject {
                                put("id", JsonPrimitive("1"))
                                put("content", JsonPrimitive("检查"))
                                put("status", JsonPrimitive("in_progress"))
                            })
                        })
                    },
                ),
                AgentPart(
                    type = "tool_result",
                    name = "update_todos",
                    callId = "t1",
                    result = buildJsonObject {
                        put("work_id", JsonPrimitive("w"))
                        put("revision", JsonPrimitive(1))
                    },
                ),
            ),
        )
        val failedTodoAndRead = AgentEvent(
            id = "a3",
            invocationId = "inv1",
            author = "assistant",
            parts = listOf(
                AgentPart(
                    type = "tool_call",
                    name = "update_todos",
                    callId = "t2",
                    args = buildJsonObject {
                        put("todos", buildJsonArray {
                            add(buildJsonObject {
                                put("id", JsonPrimitive("1"))
                                put("content", JsonPrimitive("检查"))
                                put("status", JsonPrimitive("completed"))
                            })
                        })
                    },
                ),
                AgentPart(
                    type = "tool_result",
                    name = "update_todos",
                    callId = "t2",
                    result = buildJsonObject { put("error", JsonPrimitive("rejected")) },
                ),
                AgentPart(
                    type = "tool_call",
                    name = "Read",
                    callId = "r1",
                    args = buildJsonObject { put("path", JsonPrimitive("a.ts")) },
                ),
                AgentPart(
                    type = "tool_result",
                    name = "Read",
                    callId = "r1",
                    result = buildJsonObject { put("ok", JsonPrimitive(true)) },
                ),
            ),
        )
        val secondReplyRead = AgentEvent(
            id = "a4",
            invocationId = "inv2",
            author = "assistant",
            parts = listOf(
                AgentPart(type = "tool_call", name = "Read", callId = "r2", args = buildJsonObject {
                    put("path", JsonPrimitive("b.ts"))
                }),
                AgentPart(type = "tool_result", name = "Read", callId = "r2", result = buildJsonObject {
                    put("ok", JsonPrimitive(true))
                }),
            ),
        )
        val events = listOf(
            AgentEvent(id = "u1", author = "user", parts = listOf(AgentPart(type = "text", text = "开始"))),
            todoEvent,
            AgentEvent(id = "a2", invocationId = "inv1", author = "assistant", parts = listOf(
                AgentPart(type = "text", text = "继续执行"),
            )),
            failedTodoAndRead,
            AgentEvent(id = "u2", author = "user", parts = listOf(AgentPart(type = "text", text = "新任务"))),
            secondReplyRead,
        )
        val items = buildAgentTimeline(events, buildToolExecutionIndex(events), running = false)
        val groups = items.filterIsInstance<AgentTimelineItem.ActivityGroup>()
        assertEquals(3, groups.size)
        assertEquals(listOf(false, false, true), groups.map { it.isLastActivity })
        assertEquals("w", groups[0].todos.single().workId)
        assertEquals("任务清单 0/1 · 检查", groups[0].todos.single().heading)
        assertEquals("任务清单 0/1 · 检查", groups[1].todos.single().heading)
        assertEquals(1, groups[1].todos.single().revision)
        assertTrue(groups[2].todos.isEmpty())
    }

    @Test
    fun compactionEventsAppearInChronologicalOrderAndPreserveAssistantHeader() {
        val events = listOf(
            AgentEvent(id = "u1", author = "user", parts = listOf(AgentPart(type = "text", text = "继续"))),
            AgentEvent(
                id = "c1",
                invocationId = "inv1",
                author = "system",
                parts = listOf(
                    AgentPart(
                        type = "compaction",
                        callId = "c1",
                        status = "completed",
                        text = "handoff summary",
                        result = buildJsonObject {
                            put("budgetBefore", JsonPrimitive(162_000))
                            put("budgetAfter", JsonPrimitive(24_000))
                        },
                    ),
                ),
            ),
            AgentEvent(
                id = "a1",
                invocationId = "inv1",
                author = "assistant",
                parts = listOf(AgentPart(type = "text", text = "好的，继续执行。")),
                usage = AgentUsage(inputTokens = 24_000, outputTokens = 100),
            ),
        )
        val timeline = buildAgentTimeline(events, buildToolExecutionIndex(events), running = false)
        assertEquals(3, timeline.size)
        assertTrue(timeline[0] is AgentTimelineItem.UserMessage)
        val compaction = timeline[1] as AgentTimelineItem.Compaction
        assertEquals("completed", compaction.part.status)
        assertFalse(isIdleCompaction(compaction.part))
        assertEquals("162k → 24k", formatCompactionDetail(compaction.part))
        val idlePart = AgentPart(
            type = "compaction",
            callId = "c2",
            status = "completed",
            text = "idle handoff",
            result = buildJsonObject {
                put("trigger", JsonPrimitive("idle"))
                put("budgetBefore", JsonPrimitive(248_500))
                put("budgetAfter", JsonPrimitive(14_500))
            },
        )
        assertTrue(isIdleCompaction(idlePart))
        assertFalse(isManualCompaction(idlePart))
        assertEquals("248.5k → 14.5k", formatCompactionDetail(idlePart))
        val msg = timeline[2] as AgentTimelineItem.AssistantMessage
        assertTrue(msg.isFirstInAssistantTurn)
        assertEquals(24_000, msg.aggregatedUsage?.reported?.inputTokens)
    }

    @Test
    fun manualCompactionTriggerAndCompactableHistoryDetection() {
        assertFalse(hasCompactableHistory(emptyList()))
        val userTurn = AgentEvent(
            id = "u1",
            author = "user",
            parts = listOf(AgentPart(type = "text", text = "你好")),
        )
        val completedManual = AgentEvent(
            id = "c1",
            author = "system",
            parts = listOf(
                AgentPart(
                    type = "compaction",
                    callId = "c1",
                    status = "completed",
                    text = "manual summary",
                    result = buildJsonObject { put("trigger", JsonPrimitive("manual")) },
                ),
            ),
        )
        val failedManual = AgentEvent(
            id = "c2",
            author = "system",
            parts = listOf(
                AgentPart(
                    type = "compaction",
                    callId = "c2",
                    status = "failed",
                    result = buildJsonObject { put("trigger", JsonPrimitive("manual")) },
                ),
            ),
        )
        assertTrue(isManualCompaction(completedManual.parts.first()))
        assertFalse(isIdleCompaction(completedManual.parts.first()))
        assertTrue(hasCompactableHistory(listOf(userTurn)))
        assertFalse(hasCompactableHistory(listOf(userTurn, completedManual)))
        assertTrue(hasCompactableHistory(listOf(userTurn, completedManual, userTurn.copy(id = "u2"))))
        assertTrue(hasCompactableHistory(listOf(userTurn, failedManual)))
    }

    @Test
    fun earlyTodoResultUpdatesCardWhileParallelToolRuns() {
        val callEvent = AgentEvent(
            id = "call",
            invocationId = "inv",
            responseId = "call",
            author = "assistant",
            partial = false,
            parts = listOf(
                AgentPart(
                    type = "tool_call",
                    name = "update_todos",
                    callId = "u1",
                    args = buildJsonObject {
                        put("todos", buildJsonArray {
                            add(buildJsonObject {
                                put("id", JsonPrimitive("a"))
                                put("content", JsonPrimitive("发布 Android APK"))
                                put("status", JsonPrimitive("completed"))
                            })
                            add(buildJsonObject {
                                put("id", JsonPrimitive("b"))
                                put("content", JsonPrimitive("构建 macOS"))
                                put("status", JsonPrimitive("in_progress"))
                            })
                        })
                    },
                ),
                AgentPart(
                    type = "tool_call",
                    name = "shell",
                    callId = "s1",
                    args = buildJsonObject { put("command", JsonPrimitive("./scripts/bundle-macos.sh")) },
                ),
            ),
        )
        val early = AgentEarlyToolResult(
            invocationId = "inv",
            callId = "u1",
            name = "update_todos",
            result = buildJsonObject {
                put("count", JsonPrimitive(2))
                put("completed", JsonPrimitive(1))
                put("active", JsonPrimitive(true))
            },
        )
        val before = buildToolExecutionIndex(listOf(callEvent))
        assertTrue(
            before.byCallLocation.values.none { it.call?.name == "update_todos" && it.result != null },
        )
        val index = buildToolExecutionIndex(listOf(callEvent), listOf(early))
        val card = workCards(listOf(callEvent), index).single()
        assertEquals("任务清单 1/2 · 构建 macOS", card.heading)
        assertNull(index.byCallLocation.values.single { it.call?.callId == "s1" }.result)
    }

    @Test
    fun upsertEarlyToolResultReplacesSameCall() {
        val first = AgentEarlyToolResult(invocationId = "inv", callId = "u1", name = "update_todos")
        val updated = first.copy(
            result = buildJsonObject { put("count", JsonPrimitive(1)) },
        )
        assertEquals(listOf(updated), upsertEarlyToolResult(listOf(first), updated))
        assertEquals(listOf(first), upsertEarlyToolResult(emptyList(), first))
    }

    @Test
    fun compatibilityNoticesAggregateAcrossAssistantEventsAndFormatMetrics() {
        val events = listOf(
            AgentEvent(id = "u1", author = "user", parts = listOf(AgentPart(type = "text", text = "查一下"))),
            AgentEvent(
                id = "a1",
                author = "assistant",
                parts = listOf(AgentPart(type = "tool_call", callId = "c1", name = "Read")),
                usage = AgentUsage(
                    compatibilityNotices = listOf(
                        AgentCompatibilityNotice(
                            code = "gateway_params_downgraded",
                            summary = "上游网关拒绝部分可选参数，已自动降级并省略：缓存路由键 (prompt_cache_key)",
                        ),
                    ),
                ),
            ),
            AgentEvent(
                id = "a2",
                author = "assistant",
                parts = listOf(AgentPart(type = "text", text = "完成")),
                usage = AgentUsage(inputTokens = 1200, outputTokens = 80, totalTokens = 1280),
            ),
        )
        val timeline = buildAgentTimeline(events, buildToolExecutionIndex(events), running = false)
        val message = timeline.filterIsInstance<AgentTimelineItem.AssistantMessage>().single()
        val usage = message.aggregatedUsage
        assertNotNull(usage)
        assertEquals(1, usage!!.compatibilityNotices.size)
        assertEquals("gateway_params_downgraded", usage.compatibilityNotices[0].code)
        val metrics = buildFormattedUsageMetrics(usage)
        assertNotNull(metrics)
        assertEquals(1, metrics!!.compatibilityNotices.size)
        assertTrue(metrics.summaryText.contains("参数已降级"))
    }
}
