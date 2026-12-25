package com.arloor.tuka.feature.agent

import com.arloor.tuka.core.agent.AgentPart
import kotlinx.serialization.json.Json
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Test

class AskUserAnsweredTest {
    private val json = Json { ignoreUnknownKeys = true }

    @Test
    fun `parses answered ask_user with sparse answers and snake or camel keys`() {
        val args = json.parseToJsonElement(
            """
            {
              "questions": [
                {"id": "q1", "question": "第一题"},
                {"id": "q2", "question": "第二题"},
                {"id": "q3", "question": "第三题"}
              ]
            }
            """.trimIndent(),
        )
        val result = json.parseToJsonElement(
            """
            {
              "status": "answered",
              "answers": [
                {"question_id": "q1", "custom_text": "自己填的说明"},
                {"questionId": "q3", "selected": ["方案 A", "方案 B"]}
              ]
            }
            """.trimIndent(),
        )
        val execution = ToolExecution(
            call = AgentPart(type = "tool_call", name = "ask_user", callId = "c1", args = args),
            result = AgentPart(type = "tool_result", name = "ask_user", callId = "c1", result = result),
            callLocation = null,
            resultLocation = null,
        )

        val parsed = parseAnsweredAskUser(execution)
        assertNotNull(parsed)
        assertEquals(3, parsed!!.items.size)
        assertEquals("第一题", parsed.items[0].question)
        assertEquals(emptyList<String>(), parsed.items[0].selected)
        assertEquals("自己填的说明", parsed.items[0].customText)
        assertEquals("第二题", parsed.items[1].question)
        assertEquals(emptyList<String>(), parsed.items[1].selected)
        assertEquals("", parsed.items[1].customText)
        assertEquals("第三题", parsed.items[2].question)
        assertEquals(listOf("方案 A", "方案 B"), parsed.items[2].selected)
        assertEquals("", parsed.items[2].customText)
    }

    @Test
    fun `ignores pending dismissed unavailable and errored ask_user executions`() {
        val args = json.parseToJsonElement("""{"questions":[{"id":"q1","question":"确认？"}]}""")
        val call = AgentPart(type = "tool_call", name = "ask_user", callId = "c1", args = args)

        assertNull(
            parseAnsweredAskUser(
                ToolExecution(call = call, result = null, callLocation = null, resultLocation = null),
            ),
        )
        for (payload in listOf(
            """{"status":"dismissed","note":"用户跳过"}""",
            """{"status":"unavailable","note":"scheduled"}""",
            """{"error":"timeout"}""",
        )) {
            assertNull(
                parseAnsweredAskUser(
                    ToolExecution(
                        call = call,
                        result = AgentPart(
                            type = "tool_result",
                            name = "ask_user",
                            callId = "c1",
                            result = json.parseToJsonElement(payload),
                        ),
                        callLocation = null,
                        resultLocation = null,
                    ),
                ),
            )
        }
    }
}
