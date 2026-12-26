package com.arloor.tuka.feature.agent

import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import com.arloor.tuka.core.agent.AgentEvent
import com.arloor.tuka.core.agent.AgentPart
import com.arloor.tuka.ui.TukaTheme
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class ChatRenderingTest {
    @get:Rule val rule = createComposeRule()

    @Test fun cachedBlocksPreserveFencesTablesAndImagesAcrossScroll() {
        lateinit var cache: ChatMarkdownCache
        rule.setContent {
            TukaTheme {
                val renderer = rememberMarkdownRenderer()
                SideEffect { cache = ChatMarkdownCache(renderer) }
            }
        }
        rule.runOnIdle {
            val source = "标题\n\n```kt\na\n\nb\n```\n\n|a|b|\n|---|---|\n|1|2|\n\n![alt](image.png)"
            val blocks = cache.blocks(source)
            assertSame(blocks, cache.blocks(source))
            assertEquals(4, blocks.size)
            assertEquals("a\n\nb", (blocks[1] as ChatBlock.Body).block.codeBlockOrNull()!!.code.trimEnd())
            assertEquals(listOf("1", "2"), (blocks[2] as ChatBlock.Table).table.rows.single())
            assertEquals("image.png", (blocks[3] as ChatBlock.Body).block.images.single().source)
            repeat(300) { cache.blocks("other $it") }
            assertNotSame(blocks, cache.blocks(source))
            val oversized = "oversized paragraph\n\n".repeat(520)
            val visible = cache.blocks(oversized)
            assertSame(visible, cache.blocks(oversized))
        }
    }

    @Test fun incrementalMarkdownKeepsStableParagraphsAndPreservesAmbiguousSyntax() {
        lateinit var renderer: io.noties.markwon.Markwon
        rule.setContent { TukaTheme { renderer = rememberMarkdownRenderer() } }
        rule.runOnIdle {
            val stream = StreamingMarkdown(renderer)
            val prefix = "# Heading\n\nA **stable** paragraph\n\n"
            val first = stream.update(prefix + "draft")
            fun signature(blocks: List<ChatBlock>) = blocks.map {
                if (it is ChatBlock.Body) it.block.fingerprint to it.block.images else it
            }
            for (source in listOf(
                prefix + "draft continued", prefix + "- a\n\n- b", prefix + "```kt\na\n\nb\n```",
                prefix + "| a | b |\n|---|---|\n|1|2", prefix + "[link][id]\n\n[id]: https://example.org",
                "rewritten\n\nbody", "first\n===\n\nnext", "<div>\n\ntext", "![image](file.png)",
            )) {
                val actual = stream.update(source)
                assertEquals(source, signature(parseChatBlocks(source, renderer, true)), signature(actual))
                if (source.startsWith(prefix)) assertSame(first.first(), actual.first())
            }
        }
    }

    @Test fun windowIndexesOnlyNearbyHistoryAndEvictsCachedBlocksOnTrim() {
        lateinit var cache: ChatMarkdownCache
        rule.setContent { TukaTheme { cache = ChatMarkdownCache(rememberMarkdownRenderer()) } }
        rule.waitForIdle()
        val events = List(500) { AgentEvent(id = "$it", parts = listOf(AgentPart("text", "line $it\n\n".repeat(12)))) }
        val window = ChatWindow()
        kotlinx.coroutines.runBlocking {
            window.index(events, 499, cache)
            assertEquals((491..499).toSet(), window.layouts.keys)
            window.index(events, 120, cache)
            assertTrue(120 in window.layouts && 499 in window.layouts && 240 !in window.layouts)
        }
        val blocks = cache.blocks("plain")
        cache.trim()
        assertNotSame(blocks, cache.blocks("plain"))
    }

    @Test fun mixedTableKeepsPlainCellsAndWholeTableCopyAction() {
        rule.setContent {
            TukaTheme {
                MarkdownText("|项目|详情|\n|---|---|\n|普通单元格|**强调**|", rememberMarkdownRenderer())
            }
        }
        rule.onNodeWithText("普通单元格").assertIsDisplayed()
        rule.onNodeWithContentDescription("复制表格").performClick()
        rule.onNodeWithContentDescription("表格已复制").assertIsDisplayed()
    }

    @Test fun streamingReusesHistoryAndMatchesFullTimelineUponCompletionAndRollback() {
        val history = listOf(
            AgentEvent(id = "q", author = "user"),
            AgentEvent(id = "tool", parts = listOf(AgentPart("tool_call", name = "Read"))),
            AgentEvent(id = "q2", author = "user"),
        )
        val partial = AgentEvent(id = "p", partial = true, parts = listOf(AgentPart("text", "first")))
        val current = mutableStateOf(history + partial)
        var rows = emptyList<ChatRow>()
        rule.setContent {
            val events = current.value
            val stable = if (events.lastOrNull()?.partial == true) events.dropLast(1) else events
            val result = rememberChatRows(events, stable, buildToolExecutionIndex(events), true, emptyMap())
            SideEffect { rows = result }
        }
        val first = rule.runOnIdle { rows.first() }
        val withTool = partial.copy(parts = listOf(AgentPart("tool_call", name = "shell"), AgentPart("text", "last")))
        for (events in listOf(history + partial.copy(parts = listOf(AgentPart("text", "next"))),
            history + withTool, history + withTool.copy(partial = false), history.take(2))) {
            rule.runOnIdle { current.value = events }
            rule.runOnIdle {
                assertEquals(buildAgentTimeline(events, buildToolExecutionIndex(events), true), rows.map { it.item })
                if (events.last().text == "next") assertSame(first, rows.first())
            }
        }
    }
}
