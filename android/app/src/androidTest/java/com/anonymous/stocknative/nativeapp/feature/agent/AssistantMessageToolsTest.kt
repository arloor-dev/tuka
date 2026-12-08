package com.anonymous.stocknative.nativeapp.feature.agent

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.width
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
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
    fun usageAndCopyFitOnOneLineAtPhoneWidth() {
        setContent(width = 280.dp, fontScale = 1.15f)

        composeRule.onNodeWithText("复制", useUnmergedTree = true).assertDoesNotExist()
        composeRule.onNodeWithText("83.5k tok", useUnmergedTree = true).assertDoesNotExist()
        val copy = composeRule.onNodeWithContentDescription("复制回复内容", useUnmergedTree = true)
        copy.assertIsDisplayed()
        val input = composeRule.onNodeWithText("↑ 82.8k", useUnmergedTree = true)
        val centerY = input.assertIsDisplayed().fetchSemanticsNode().boundsInRoot.center.y
        for (label in listOf("↓ 614", "思考 232", "缓存 82.0k", "99%")) {
            val bounds = composeRule.onNodeWithText(label, useUnmergedTree = true)
                .assertIsDisplayed().fetchSemanticsNode().boundsInRoot
            assertEquals(label, centerY, bounds.center.y, 2f)
        }
        val copyBounds = copy.fetchSemanticsNode().boundsInRoot
        assertTrue(centerY in copyBounds.top..copyBounds.bottom)
    }

    @Test
    fun narrowLargeTextWrapsWithoutScrollingOrHidingCacheBadge() {
        setContent(width = 180.dp, fontScale = 1.3f)

        val input = composeRule.onNodeWithText("↑ 82.8k", useUnmergedTree = true)
        val centerY = input.assertIsDisplayed().fetchSemanticsNode().boundsInRoot.center.y
        val badge = composeRule.onNodeWithText("99%", useUnmergedTree = true).assertIsDisplayed()
        val cache = composeRule.onNodeWithText("缓存 82.0k", useUnmergedTree = true).assertIsDisplayed()

        composeRule.onNodeWithTag("agent.usage-stats")
            .assert(SemanticsMatcher.keyNotDefined(SemanticsProperties.HorizontalScrollAxisRange))

        val badgeY = badge.fetchSemanticsNode().boundsInRoot.center.y
        assertTrue(badgeY > centerY)
        assertEquals(cache.fetchSemanticsNode().boundsInRoot.center.y, badgeY, 2f)
    }

    private fun setContent(width: Dp, fontScale: Float = 1f) {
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
                    Box(Modifier.width(width)) {
                        AssistantMessageTools(copyableText = "回复正文", usage = usage)
                    }
                }
            }
        }
    }
}
