package com.anonymous.stocknative.nativeapp.feature.agent

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.width
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import com.anonymous.stocknative.nativeapp.core.agent.AgentUsage
import com.anonymous.stocknative.nativeapp.ui.StockNativeTheme
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class AssistantMessageToolsTest {
    @get:Rule
    val composeRule = createComposeRule()

    @Test
    fun copyStaysLeftAndUsageStaysRightOnOneLineAtPhoneWidth() {
        setContent(width = 328.dp, fontScale = 1.15f)

        val copyLabel = composeRule.onNodeWithText("复制", useUnmergedTree = true).assertIsDisplayed()
        composeRule.onNodeWithText("83.5k tok", substring = true, useUnmergedTree = true).assertDoesNotExist()
        val copy = composeRule.onNodeWithContentDescription("复制回复内容", useUnmergedTree = true)
        val centerY = assertUsageText(ellipsized = false)
        val badge = composeRule.onNodeWithText("99%", useUnmergedTree = true).assertIsDisplayed()
        val badgeBounds = badge.fetchSemanticsNode().boundsInRoot
        assertEquals(centerY, badgeBounds.center.y, 2f)
        val copyBounds = copy.assertIsDisplayed().fetchSemanticsNode().boundsInRoot
        assertTrue(centerY in copyBounds.top..copyBounds.bottom)
        val copyLabelBounds = copyLabel.fetchSemanticsNode().boundsInRoot
        assertTrue(centerY in copyLabelBounds.top..copyLabelBounds.bottom)
        val footer = composeRule.onNodeWithTag("message-tools-container").fetchSemanticsNode().boundsInRoot
        assertEquals(with(composeRule.density) { 8.dp.toPx() }, copyBounds.left - footer.left, 2f)
        assertEquals(with(composeRule.density) { 6.dp.toPx() }, footer.right - badgeBounds.right, 2f)
    }

    @Test
    fun usageStaysRightWithoutCopy() {
        setContent(width = 280.dp, copyableText = "")

        composeRule.onNodeWithContentDescription("复制回复内容", useUnmergedTree = true).assertDoesNotExist()
        val footer = composeRule.onNodeWithTag("message-tools-container").fetchSemanticsNode().boundsInRoot
        val badge = composeRule.onNodeWithText("99%", useUnmergedTree = true).assertIsDisplayed()
        assertEquals(
            with(composeRule.density) { 6.dp.toPx() },
            footer.right - badge.fetchSemanticsNode().boundsInRoot.right,
            2f,
        )
    }

    @Test
    fun narrowLargeTextEllipsizesWithoutWrappingOrScrolling() {
        setContent(width = 180.dp, fontScale = 1.3f)

        val centerY = assertUsageText(ellipsized = true)
        val badge = composeRule.onNodeWithText("99%", useUnmergedTree = true).assertIsDisplayed()
        assertEquals(centerY, badge.fetchSemanticsNode().boundsInRoot.center.y, 2f)

        composeRule.onNodeWithTag("agent.usage-stats")
            .assert(SemanticsMatcher.keyNotDefined(SemanticsProperties.HorizontalScrollAxisRange))
    }

    private fun assertUsageText(ellipsized: Boolean): Float {
        val text = composeRule.onNodeWithText(
            "↑ 82.8k\u2002↓ 614\u2002思考 232\u2002缓存 82.0k",
            useUnmergedTree = true,
        ).assertIsDisplayed()
        text.performSemanticsAction(SemanticsActions.GetTextLayoutResult) { action ->
            val results = mutableListOf<TextLayoutResult>()
            assertTrue(action(results))
            val layout = results.single()
            assertEquals(1, layout.lineCount)
            assertEquals(ellipsized, layout.isLineEllipsized(0))
        }
        return text.fetchSemanticsNode().boundsInRoot.center.y
    }

    private fun setContent(width: Dp, fontScale: Float = 1f, copyableText: String = "回复正文") {
        val usage = replyUsageFor(
            AgentUsage(
                inputTokens = 82_800,
                outputTokens = 614,
                thinkingTokens = 232,
                cachedTokens = 82_001,
                totalTokens = 83_500,
            ),
        )
        composeRule.setContent {
            CompositionLocalProvider(LocalDensity provides Density(LocalDensity.current.density, fontScale)) {
                StockNativeTheme {
                    Box(Modifier.width(width).testTag("message-tools-container")) {
                        AssistantMessageTools(copyableText = copyableText, usage = usage)
                    }
                }
            }
        }
    }
}
