package com.arloor.tuka.feature.agent

import com.arloor.tuka.core.agent.AgentEvent
import com.arloor.tuka.core.agent.AgentPart
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ChatRowsTest {
    @Test fun onlyLiteralCellsTakeTheCheapPath() {
        for (text in listOf("正常", "任务 1", "3.14%", "-42", "OK", "12 ms")) {
            assertTrue(text, isLiteralCell(text))
        }
        for (text in listOf("`code`", "**strong**", "_em_", "[url](https://example.org)", "~~old~~",
            "<https://example.org>", "&amp;", "1. list", "---", "- item", "\\*", "a\nb")) {
            assertFalse(text, isLiteralCell(text))
        }
    }

    @Test fun chunksCoverEveryBlockOnceWithoutDuplicatingTheFooter() {
        val body = (1..17).joinToString("\n\n") { "paragraph $it" }
        val reply = AgentEvent(id = "r", parts = listOf(AgentPart("text", body)))
        val item = AgentTimelineItem.AssistantMessage("msg:r", 1, reply, null, true)
        val counts = mapOf(body to 17)
        val rows = chatRows(listOf(item), counts)
        assertEquals((0..16).toList(), rows.flatMap { it.blocks!!.toList() })
        assertEquals("msg:r", rows.first().key)
        assertEquals(rows.size, rows.distinctBy { it.key }.size)
        assertEquals(rows.last(), rows.single { it.last })
        assertEquals(rows.first(), rows.single { !it.continuation })
        for (event in listOf(reply.copy(partial = true), reply.copy(parts = reply.parts + reply.parts))) {
            assertEquals(null, chatRows(listOf(item.copy(event = event)), counts).single().blocks)
        }
    }

    @Test fun incrementalTurnRetainsGlobalCallLocationsAndMatchesFullProjection() {
        val question = AgentEvent(id = "q", author = "user")
        val history = listOf(question, AgentEvent(id = "a", parts = listOf(AgentPart("text", "done"))))
        val events = history + listOf(
            question.copy(id = "q2"),
            AgentEvent(id = "call", invocationId = "turn", parts = listOf(AgentPart("tool_call", name = "Read", callId = "1"))),
            AgentEvent(id = "result", invocationId = "turn", parts = listOf(AgentPart("tool_result", callId = "1"))),
            AgentEvent(id = "partial", partial = true, parts = listOf(AgentPart("thinking", "think"), AgentPart("text", "next"))),
        )
        val tools = buildToolExecutionIndex(events)
        val tail = buildAgentTimeline(events, tools, true, history.size)
        assertEquals(buildAgentTimeline(events, tools, true).drop(2), tail)
        val group = tail.filterIsInstance<AgentTimelineItem.ActivityGroup>().single()
        val call = group.steps.filterIsInstance<ActivityStep.ToolCall>().single()
        assertEquals(ToolPartLocation(3, 0), call.execution.callLocation)
        assertEquals(ToolPartLocation(4, 0), call.execution.resultLocation)
    }
}
