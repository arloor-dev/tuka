package com.anonymous.stocknative.nativeapp.feature.agent

import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createComposeRule
import com.anonymous.stocknative.nativeapp.core.agent.AgentEvent
import com.anonymous.stocknative.nativeapp.core.agent.AgentPart
import com.anonymous.stocknative.nativeapp.ui.StockNativeTheme
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test

class ComposerMenuTest {
    @get:Rule val rule = createComposeRule()
    private val plus get() = rule.onNodeWithTag("agent.attach")
    private val plan get() = rule.onNodeWithTag("agent.plan")
    private val input get() = rule.onNodeWithTag("agent.input")
    private var picked = ""

    private fun show(state: AgentUiState) {
        rule.setContent {
            StockNativeTheme {
                AgentChatContent(
                    uiState = state, authenticating = false, onLogin = { _, _ -> },
                    onOpenDrawer = {}, onOpenTargetManager = {}, onRetryConnection = {},
                    onNewChat = {}, onConsumePendingPrompt = {}, onSend = { error("unexpected send") },
                    onStop = {}, onExitPlan = { _, done -> done(Result.success(Unit)) },
                    onRollback = { _, _ -> }, onDismissError = {}, onSelectModel = {}, onSelectProject = {},
                    onAttachImage = { picked = "image" }, onPasteImages = {},
                    onAttachFile = { picked = "file" }, onAttachCamera = { picked = "camera" },
                    onRemoveImage = {}, onRemoveFile = {}, onOpenFile = { _, _, _ -> },
                    onAnswerQuestion = {}, onDismissQuestion = {}, onBeginQueuedMessageEdit = {},
                    onCancelQueuedMessageEdit = {}, onUpdateQueuedMessage = { _, _ -> }, onDeleteQueuedMessage = {},
                )
            }
        }
    }

    @Test fun attachmentsAreDirectActionsAndPlanKeepsDraft() {
        show(AgentUiState(selectedModel = "openai"))
        rule.onNodeWithText("Auto").assertDoesNotExist()
        plan.assertDoesNotExist()
        for (source in listOf("camera", "image", "file")) {
            plus.performClick()
            rule.onNodeWithTag("agent.attach-$source").assertIsDisplayed().performClick()
            rule.runOnIdle { assertEquals(source, picked) }
            plan.assertDoesNotExist()
        }
        input.performClick().performTextInput("草稿")
        plus.performClick()
        plan.assertIsNotSelected().performClick()
        rule.waitForIdle()
        input.assertIsFocused().assertTextContains("/plan 草稿")
        input.performTextInput("续")
        plus.performClick()
        plan.assertIsSelected().performClick()
        input.assertTextContains("草稿续")
    }

    @Test fun planRemainsAvailableWithoutAttachments() {
        show(AgentUiState(selectedModel = "text-only"))
        plus.performClick()
        rule.onNodeWithTag("agent.attach-image").assertDoesNotExist()
        rule.onNodeWithTag("agent.attach-file").assertDoesNotExist()
        plan.assertIsEnabled().performClick()
        rule.waitForIdle()
        input.performTextInput("需求")
        input.assertTextContains("/plan 需求")
    }

    @Test fun pendingPlanOpensOnlyFromInlineCard() {
        val events = listOf(
            AgentEvent(author = "user", parts = listOf(AgentPart(type = "text", text = "/plan 测试"))),
            AgentEvent(invocationId = "turn", parts = listOf(
                AgentPart(type = "tool_call", name = "write_artifact", callId = "1", args = buildJsonObject {
                    put("type", "implementation_plan")
                    put("title", "测试方案")
                    put("content", "正文")
                }),
                AgentPart(type = "tool_result", name = "write_artifact", callId = "1", result = buildJsonObject {
                    put("work_id", "work")
                    put("revision", 1)
                    put("approval", "/approve 12345678-1234-1234-1234-123456789012")
                }),
            )),
        )
        show(AgentUiState(activeSessionId = "test", events = events))
        rule.onNodeWithText("审阅 v1", substring = true).assertDoesNotExist()
        rule.onNodeWithText("实施方案 · 测试方案").performClick()
        rule.onNodeWithText("批准并执行").assertIsEnabled()
        rule.onNodeWithText("提出修改").performClick()
        rule.waitForIdle()
        input.assertIsFocused()
        plus.performClick()
        plan.assertIsSelected()
        rule.onNodeWithText("审阅 v1", substring = true).assertDoesNotExist()
    }
}
