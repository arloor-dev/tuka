package com.anonymous.stocknative.nativeapp.feature.agent

import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import com.anonymous.stocknative.nativeapp.core.agent.AgentPart
import com.anonymous.stocknative.nativeapp.ui.StockNativeTheme
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import org.junit.Rule
import org.junit.Test

class McpTimelineTest {
    @get:Rule val compose = createComposeRule()

    @Test
    fun showResultBeforeCall() {
        val result = AgentPart(type = "tool_result", name = "mcp_call", result = buildJsonObject {
            put("server", JsonPrimitive("github"))
            put("name", JsonPrimitive("list_issues"))
            put("error", JsonPrimitive("uncertain"))
            put("error_code", JsonPrimitive("outcome_unknown"))
        })
        compose.setContent {
            StockNativeTheme {
                CompactToolCallStepRow(ToolExecution(null, result, null, null), false, false) {}
            }
        }
        compose.onNodeWithText("调用 MCP", useUnmergedTree = true).assertIsDisplayed()
        compose.onNodeWithText("结果未知 · github · list_issues", useUnmergedTree = true).assertIsDisplayed()
    }
}
