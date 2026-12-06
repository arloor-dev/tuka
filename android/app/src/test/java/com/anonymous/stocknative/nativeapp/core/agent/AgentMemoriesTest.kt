package com.anonymous.stocknative.nativeapp.core.agent

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AgentMemoriesTest {
    private val draft = AgentMemoryDraft(
        name = "回答语言",
        summary = "用中文回答: \"简洁\"",
        category = "preference",
        scope = "global",
        body = "  默认使用简体中文。\n",
    )

    @Test
    fun `content quotes frontmatter strings and keeps body`() {
        val content = buildAgentMemoryContent(draft)
        assertEquals(
            "---\nname: \"回答语言\"\nsummary: \"用中文回答: \\\"简洁\\\"\"\n" +
                "category: preference\nscope: \"global\"\n---\n\n默认使用简体中文。\n",
            content,
        )
        assertEquals("默认使用简体中文。", agentMemoryBody(content))
    }

    @Test
    fun `body strips server frontmatter with crlf`() {
        val content = "---\r\nname: a\r\nrevision: abc\r\n---\r\n\r\n# 标题\r\n正文\r\n"
        assertEquals("# 标题\n正文", agentMemoryBody(content))
        assertEquals("纯正文", agentMemoryBody("纯正文\n"))
        assertEquals("", agentMemoryBody("---\nname: broken\n"))
    }

    @Test
    fun `path sanitizes name and avoids collisions`() {
        assertEquals("notes/回答-语言.md", agentMemoryPathForName(" 回答 语言 ", emptyList()))
        assertEquals("notes/a-b-c.md", agentMemoryPathForName("a/b\\c", emptyList()))
        assertEquals("notes/note.md", agentMemoryPathForName("...", emptyList()))
        assertEquals(
            "notes/x-3.md",
            agentMemoryPathForName("x", listOf("notes/x.md", "notes/x-2.md")),
        )
        val long = agentMemoryPathForName("长".repeat(80), emptyList())
        assertEquals("notes/${"长".repeat(48)}.md", long)
    }

    @Test
    fun `validation rejects empty fields and global project scope`() {
        assertNull(validateAgentMemoryDraft(draft))
        assertNotNull(validateAgentMemoryDraft(draft.copy(summary = " ")))
        val project = validateAgentMemoryDraft(draft.copy(category = "project"))
        assertTrue(project.orEmpty().contains("global"))
        assertNull(validateAgentMemoryDraft(draft.copy(category = "project", scope = "stock-project")))
        assertNotNull(validateAgentMemoryDraft(draft.copy(body = "x".repeat(33 * 1024))))
    }

    @Test
    fun `error message maps memory status codes`() {
        assertTrue(agentMemoryErrorMessage(409, "fallback").contains("已被修改"))
        assertTrue(agentMemoryErrorMessage(413, "fallback").contains("200"))
        assertEquals("fallback", agentMemoryErrorMessage(500, "fallback"))
        assertEquals("fallback", agentMemoryErrorMessage(null, "fallback"))
    }
}
