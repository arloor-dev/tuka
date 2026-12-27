package com.arloor.tuka.feature.agent

import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToIndex
import androidx.compose.ui.unit.dp
import com.arloor.tuka.ui.TukaTheme
import kotlinx.coroutines.CompletableDeferred
import org.junit.Assert.assertEquals
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class MermaidDiagramTest {
    @get:Rule val rule = createComposeRule()

    @Test fun viewerTimeoutReleasesBrowserAndRetryCanFinish() {
        val attempts = mutableListOf<(Boolean) -> Unit>()
        var releases = 0
        rule.mainClock.autoAdvance = false
        rule.setContent {
            TukaTheme {
                MermaidViewer(onDismiss = {}) { onLoaded ->
                    DisposableEffect(Unit) {
                        attempts.add(onLoaded)
                        onDispose { releases++ }
                    }
                }
            }
        }
        val loading = rule.onNodeWithTag("agent.mermaid-viewer-loading")
        rule.mainClock.advanceTimeBy(14_000)
        loading.assertIsDisplayed()
        rule.mainClock.advanceTimeBy(1_100)
        loading.assertDoesNotExist()
        rule.onNodeWithText("图表加载失败").assertIsDisplayed()
        rule.runOnIdle { assertEquals(1, releases) }

        rule.onNodeWithText("重试").performClick()
        rule.mainClock.advanceTimeBy(100)
        loading.assertIsDisplayed()
        rule.runOnIdle {
            assertEquals(2, attempts.size)
            attempts.last()(true)
        }
        rule.mainClock.advanceTimeBy(16_000)
        loading.assertDoesNotExist()
        rule.onNodeWithText("图表加载失败").assertDoesNotExist()
        rule.runOnIdle { assertEquals(1, releases) }
    }

    @Test fun scrollBackReusesPaintedPreviewAndHeight() {
        lateinit var cache: ChatMarkdownCache
        rule.setContent {
            TukaTheme {
                val renderer = rememberMarkdownRenderer()
                val list = rememberLazyListState()
                cache = remember { ChatMarkdownCache(renderer, list) }
                LazyColumn(Modifier.testTag("list"), state = list) {
                    item {
                        MarkdownText("```mermaid\nflowchart TD\n A[开始] --> B[结束]\n```", renderer, cache = cache)
                    }
                    items(40) { Spacer(Modifier.height(100.dp)) }
                }
            }
        }
        val preview = rule.onNodeWithTag("agent.mermaid-preview")
        rule.waitUntil(20_000) { cache.diagrams.putCount() > 0 }
        preview.assertIsDisplayed()
        val bounds = preview.fetchSemanticsNode().boundsInRoot
        val original = cache.diagrams.snapshot().values.single() as MermaidPreview.Image
        val bitmap = original.bitmap
        val pixels = IntArray(bitmap.width * bitmap.height)
        bitmap.getPixels(pixels, 0, bitmap.width, 0, 0, bitmap.width, bitmap.height)
        assertTrue("empty WebView snapshot", pixels.count { it ushr 24 > 0 } > 100)
        val list = rule.onNodeWithTag("list")
        repeat(3) {
            list.performScrollToIndex(30)
            preview.assertDoesNotExist()
            list.performScrollToIndex(0)
            preview.assertIsDisplayed()
            assertEquals(bounds, preview.fetchSemanticsNode().boundsInRoot)
            assertSame(original, cache.diagrams.snapshot().values.single())
        }
        assertTrue(cache.diagrams.hitCount() >= 3)
        assertEquals(1, cache.diagrams.putCount())
        preview.performClick()
        rule.onNodeWithTag("agent.mermaid-viewer").assertIsDisplayed()
        rule.waitUntil(10_000) {
            rule.onAllNodesWithTag("agent.mermaid-viewer-loading").fetchSemanticsNodes().isEmpty()
        }
        rule.onNodeWithText("图表加载失败").assertDoesNotExist()
        rule.onNodeWithContentDescription("关闭图表").performClick()
        preview.assertIsDisplayed()
        rule.runOnIdle { cache.trim() }
        assertEquals(0, cache.diagrams.size())
    }

    @Test fun coldDiagramsWaitForScrollAndShareOneRender() {
        val finishScroll = CompletableDeferred<Unit>()
        lateinit var cache: MermaidCache
        rule.setContent {
            TukaTheme {
                val list = rememberLazyListState()
                cache = remember { MermaidCache(list) }
                LaunchedEffect(list) {
                    list.scroll {
                        scrollBy(list.layoutInfo.viewportSize.height.toFloat())
                        finishScroll.await()
                    }
                }
                LazyColumn(Modifier.fillMaxSize(), state = list) {
                    item { Spacer(Modifier.fillParentMaxSize()) }
                    items(2) { NativeMermaidDiagram("flowchart LR\n A --> B", cache) }
                }
            }
        }
        rule.onAllNodesWithTag("agent.mermaid-diagram").assertCountEquals(2)
        rule.onNodeWithTag("agent.mermaid-renderer").assertDoesNotExist()
        assertEquals(0, cache.putCount())
        finishScroll.complete(Unit)
        rule.waitUntil(20_000) {
            rule.onAllNodesWithTag("agent.mermaid-preview").fetchSemanticsNodes().size == 2
        }
        rule.onNodeWithTag("agent.mermaid-renderer").assertDoesNotExist()
        assertEquals(1, cache.putCount())
    }

    @Test fun sizeThemeAndSourceAreIndependentAndInvalidDiagramsFallBack() {
        val width = mutableStateOf(300.dp)
        val dark = mutableStateOf(false)
        val source = mutableStateOf("flowchart TD\n" + (1..20).joinToString(" --> ") { "A$it" })
        val cache = MermaidCache(null)
        rule.setContent {
            TukaTheme(dark.value) {
                NativeMermaidDiagram(source.value, cache, Modifier.width(width.value))
            }
        }
        rule.waitUntil(20_000) { cache.putCount() == 1 }
        rule.onNodeWithContentDescription("查看完整图表").assertIsDisplayed()
        rule.runOnIdle { width.value = 240.dp }
        rule.waitUntil(20_000) { cache.putCount() == 2 }
        rule.runOnIdle { dark.value = true }
        rule.waitUntil(20_000) { cache.putCount() == 3 }
        rule.onNodeWithTag("agent.mermaid-preview").assertIsDisplayed()
        rule.runOnIdle { source.value = "not a diagram" }
        rule.waitUntil(20_000) { cache.putCount() == 4 }
        rule.onNodeWithText("流程图渲染失败，已显示 Mermaid 源码。").assertIsDisplayed()
        rule.onNodeWithTag("agent.mermaid-preview").assertDoesNotExist()
    }
}
