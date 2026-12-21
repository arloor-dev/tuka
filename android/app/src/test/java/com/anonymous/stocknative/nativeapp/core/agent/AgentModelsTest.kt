package com.anonymous.stocknative.nativeapp.core.agent

import com.anonymous.stocknative.nativeapp.di.createAppJson
import kotlinx.serialization.json.Json
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AgentModelsTest {
    private val json = Json { ignoreUnknownKeys = true }

    @Test
    fun `responses connections preserve identity and model hints`() {
        val id = "responses-" + "a".repeat(32)
        val info = json.decodeFromString<AgentModelInfo>(
            """{"name":"$id","displayName":"Router","providerType":"third-party-responses","supportsImages":false}""",
        )
        assertEquals("Router", info.displayName)
        assertEquals(id, info.name)
        assertEquals("三方 Responses API", agentModelSubtitle(id))
        assertTrue(agentModelIcon(id) != agentModelIcon(AGENT_MODEL_DEEPSEEK))
        val option = json.decodeFromString<AgentModelOption>(
            """{"id":"org/a:free","advertisedDefaultThinking":"high","defaultThinking":"auto"}""",
        )
        assertTrue(option.thinkingLevels.isEmpty())
        assertEquals("自动（服务端默认 high）", agentThinkingLevelLabel(option.defaultThinking, option))
    }

    @Test
    fun `grok model exposes label icon and image capability`() {
        assertEquals("Grok", agentModelLabel(AGENT_MODEL_GROK))
        assertTrue(agentModelSupportsImages(AGENT_MODEL_GROK))
        assertEquals(false, agentModelSupportsFiles(AGENT_MODEL_GROK))
        assertTrue(agentModelSupportsFiles(AGENT_MODEL_OPENAI))
        assertTrue(agentModelIcon(AGENT_MODEL_GROK) != agentModelIcon(AGENT_MODEL_DEEPSEEK))
    }

    @Test
    fun `deepseek model supports images but not files`() {
        assertTrue(agentModelSupportsImages(AGENT_MODEL_DEEPSEEK))
        assertEquals(false, agentModelSupportsFiles(AGENT_MODEL_DEEPSEEK))
        assertEquals("深度推理，支持图像理解", agentModelSubtitle(AGENT_MODEL_DEEPSEEK))
    }

    @Test
    fun `agent settings decode grok in available models`() {
        val settings = json.decodeFromString<AgentSettings>(
            """{"defaultModel":"grok","models":["deepseek","openai","grok"]}""",
        )
        assertEquals(AGENT_MODEL_GROK, settings.defaultModel)
        assertEquals(listOf(AGENT_MODEL_DEEPSEEK, AGENT_MODEL_OPENAI, AGENT_MODEL_GROK), settings.models)
    }

    @Test
    fun `session list decodes lightweight paginated items`() {
        val response = json.decodeFromString<SessionListResponse>(
            """
            {
              "sessions": [{
                "id": "session-1",
                "title": "第一段对话",
                "updatedAt": "2026-08-08T00:00:00Z"
              }, {
                "id": "session-schedule",
                "title": "早报",
                "source": "schedule",
                "running": true,
                "updatedAt": "2026-08-08T00:01:00Z",
                "starred": true
              }],
              "nextCursor": "next-page",
              "hasMore": true
            }
            """.trimIndent(),
        )

        assertEquals(listOf("session-1", "session-schedule"), response.sessions.map { it.id })
        assertEquals("第一段对话", response.sessions[0].title)
        assertNull(response.sessions[0].source)
        assertNull(response.sessions[0].running)
        assertEquals(true, response.sessions[1].running)
        assertEquals(false, response.sessions[0].starred)
        assertEquals("schedule", response.sessions[1].source)
        assertTrue(response.sessions[1].isScheduled())
        assertTrue(response.sessions[1].starred)
        assertEquals("next-page", response.nextCursor)
        assertTrue(response.hasMore)
    }

    @Test
    fun `session list preserves projectId and project helpers`() {
        val response = json.decodeFromString<SessionListResponse>(
            """
            {
              "sessions": [{
                "id": "session-1",
                "title": "实现项目选择",
                "projectId": "proj-tuka"
              }]
            }
            """.trimIndent(),
        )
        assertEquals("proj-tuka", response.sessions[0].projectId)
        val projects = json.decodeFromString<AgentProjectListResponse>(
            """{"projects":[{"id":"proj-tuka","name":"tuka","roots":["/Users/arloor/tuka","/tmp/extra"]}]}""",
        ).projects
        assertEquals("tuka", projectDisplayName(projects, "proj-tuka"))
        assertEquals(DEFAULT_PROJECT_NAME, projectDisplayName(projects, null))
        assertEquals("未知项目", projectDisplayName(projects, "missing"))
        assertEquals("缓存项目", projectDisplayName(emptyList(), "missing", fallbackName = "缓存项目"))
        assertEquals("tuka", projectDisplayName(projects, "proj-tuka", fallbackName = "旧缓存"))
        assertEquals("tuka · 2 个文件夹", projects[0].rootHint())
    }

    @Test
    fun `session detail decodes typed parts and usage`() {
        val detail = json.decodeFromString<SessionDetailResponse>(
            """
            {
              "session": {"id": "session-1", "title": "对话"},
              "running": true,
              "events": [
                {
                  "id": "e-1",
                  "author": "user",
                  "timestamp": "2026-08-08T00:00:00Z",
                  "parts": [{"type": "text", "text": "你好"}]
                },
                {
                  "id": "e-2",
                  "responseId": "inv|user:0",
                  "invocationId": "inv",
                  "author": "assistant",
                  "timestamp": "2026-08-08T00:00:01Z",
                  "parts": [
                    {"type": "thinking", "text": "先想想"},
                    {"type": "hosted_tool_status", "name": "web_search", "callId": "ws-1", "status": "searching"},
                    {"type": "tool_call", "name": "web_search", "callId": "c-1", "args": {"q": "x"}},
                    {"type": "text", "text": "你好!"}
                  ],
                  "usage": {"inputTokens": 10, "outputTokens": 5, "totalTokens": 15}
                }
              ]
            }
            """.trimIndent(),
        )

        assertEquals("session-1", detail.session?.id)
        assertTrue(detail.running)
        assertEquals(2, detail.events.size)
        val assistant = detail.events[1]
        assertTrue(assistant.parts[0].isThinking)
        assertTrue(assistant.parts[1].isHostedToolStatus)
        assertEquals("searching", assistant.parts[1].status)
        assertTrue(assistant.parts[2].isToolCall)
        assertEquals("web_search", assistant.parts[2].name)
        assertEquals("你好!", assistant.text)
        assertEquals(15, assistant.usage?.totalTokens)
    }

    @Test
    fun `event text joins only text parts`() {
        val event = AgentEvent(
            id = "e-1",
            parts = listOf(
                AgentPart(type = "thinking", text = "思考"),
                AgentPart(type = "text", text = "正式"),
                AgentPart(type = "text", text = "回复"),
            ),
        )
        assertEquals("正式回复", event.text)
        assertNull(event.responseId)
    }

    @Test
    fun `hosted tool status labels distinguish known and unknown tools`() {
        assertEquals(HostedToolKind.WebSearch, agentHostedToolKind("web_search_call"))
        assertEquals(HostedToolKind.ComputerUse, agentHostedToolKind("computer_use_preview"))
        assertEquals("正在搜索网页", agentHostedToolStatusLabel("web_search", "searching"))
        assertEquals("文件搜索完成", agentHostedToolStatusLabel("file_search", "completed"))
        assertEquals("正在执行代码", agentHostedToolStatusLabel("code_interpreter", "in_progress"))
        assertEquals(HostedToolKind.ImageSearch, agentHostedToolKind("search_images"))
        assertEquals("正在搜索图片", agentHostedToolStatusLabel("search_images", "in_progress"))
        assertEquals("图片理解完成", agentHostedToolStatusLabel("view_image", "completed"))
        assertEquals("正在理解 X 视频", agentHostedToolStatusLabel("view_x_video", "in_progress"))
        assertEquals("图片生成失败", agentHostedToolStatusLabel("image_generation", "failed"))
        assertEquals("正在使用托管工具 vector_lookup", agentHostedToolStatusLabel("vector_lookup", "running"))
        assertTrue(agentHostedToolStatusTerminal("cancelled"))
    }

    @Test
    fun `document mime type is inferred from supported extension`() {
        assertEquals("application/pdf", agentDocumentMimeType("annual-report.PDF"))
        assertEquals("text/markdown", agentDocumentMimeType("notes.md"))
        assertEquals("text/plain", agentDocumentMimeType("main.kt"))
        assertNull(agentDocumentMimeType("archive.zip"))
    }

    @Test
    fun `image mime type uses declared type or supported extension`() {
        assertEquals("image/webp", agentImageMimeType("chart.bin", "image/webp"))
        assertEquals("image/jpeg", agentImageMimeType("photo.JPG", null))
        assertNull(agentImageMimeType("document.pdf", "application/pdf"))
    }

    @Test
    fun `scheduled task list decodes feishu delivery fields`() {
        val response = json.decodeFromString<AgentScheduleListResponse>(
            """
            {
              "schedules": [{
                "id": 1,
                "name": "早报",
                "prompt": "总结行情",
                "scheduleKind": "weekdays",
                "timeOfDay": "08:30",
                "timezone": "Asia/Shanghai",
                "enabled": true,
                "scheduleLabel": "每个工作日 08:30",
                "nextRunAt": "2026-08-28T00:30:00Z",
                "lastStatus": "success"
              }]
            }
            """.trimIndent(),
        )
        assertEquals(1, response.schedules.size)
        assertEquals("早报", response.schedules[0].name)
        assertEquals("每个工作日 08:30", response.schedules[0].scheduleLabel)
        assertEquals("上次成功", agentScheduleStatusLabel(response.schedules[0].lastStatus))
    }

    @Test
    fun `app json coerces null events list in run events and session detail`() {
        val appJson = createAppJson()
        val runEvents = appJson.decodeFromString<RunEventsResponse>(
            """{"events":null,"nextCursor":42,"running":true}""",
        )
        assertTrue(runEvents.events.isEmpty())
        assertEquals(42L, runEvents.nextCursor)
        assertTrue(runEvents.running)

        val detail = appJson.decodeFromString<SessionDetailResponse>(
            """{"session":{"id":"session-1","title":"对话"},"events":null,"running":true}""",
        )
        assertEquals("session-1", detail.session?.id)
        assertTrue(detail.events.isEmpty())
        assertTrue(detail.running)
    }
}
