package com.anonymous.stocknative.nativeapp.feature.agent

import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createComposeRule
import com.anonymous.stocknative.nativeapp.core.agent.AgentEvent
import com.anonymous.stocknative.nativeapp.core.agent.AgentPart
import com.anonymous.stocknative.nativeapp.core.agent.AgentProject
import com.anonymous.stocknative.nativeapp.core.agent.TukaCapabilitiesFeatures
import com.anonymous.stocknative.nativeapp.core.agent.TukaCapabilitiesResponse
import com.anonymous.stocknative.nativeapp.core.agent.TukaTarget
import com.anonymous.stocknative.nativeapp.ui.StockNativeTheme
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class ComposerMenuTest {
    @get:Rule val rule = createComposeRule()
    private val plus get() = rule.onNodeWithTag("agent.attach")
    private val plan get() = rule.onNodeWithTag("agent.plan")
    private val input get() = rule.onNodeWithTag("agent.input")
    private var picked = ""

    private fun show(state: AgentUiState) = show { state }

    private fun show(state: () -> AgentUiState) {
        rule.setContent {
            StockNativeTheme {
                AgentChatContent(
                    uiState = state(), authenticating = false, onLogin = { _, _ -> },
                    onOpenDrawer = {}, onOpenTargetManager = {}, onRetryConnection = {},
                    onNewChat = {}, onConsumePendingPrompt = {}, onSend = { _, _ -> error("unexpected send") },
                    onStop = {},
                    onRollback = { _, _ -> }, onDismissError = {}, onSelectModel = {}, onSelectProject = {},
                    onAttachImage = { picked = "image" }, onPasteImages = {},
                    onAttachFile = { picked = "file" }, onAttachCamera = { picked = "camera" },
                    onCompact = { picked = "compact" },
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
        input.assertIsFocused().assertTextContains("草稿")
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
        input.assertTextContains("需求")
    }

    @Test fun failedPlanRestoresComposerMode() {
        show(AgentUiState(pendingComposerPrompt = ComposerDraft("重新调研", "plan")))
        input.assertTextContains("重新调研")
        plus.performClick()
        plan.assertIsSelected()
    }

    @Test fun manualCompactionRequiresServerSupportAndAvailableHistory() {
        val state = mutableStateOf(AgentUiState(activeSessionId = "test", canCompact = true))
        show { state.value }
        plus.performClick()
        val compact = rule.onNodeWithTag("agent.compact")
        compact.assertIsNotEnabled()
        rule.runOnIdle {
            state.value = state.value.copy(
                capabilities = TukaCapabilitiesResponse(features = TukaCapabilitiesFeatures(manualCompaction = true)),
                canCompact = false,
            )
        }
        compact.assertIsNotEnabled()
        rule.runOnIdle { state.value = state.value.copy(canCompact = true, compacting = true) }
        compact.assertIsNotEnabled()
        rule.runOnIdle { state.value = state.value.copy(compacting = false) }
        compact.assertIsEnabled().performClick()
        rule.runOnIdle { assertEquals("compact", picked) }
    }

    @Test fun todosToggleInsideConversation() {
        val events = listOf(
            AgentEvent(author = "user", parts = listOf(AgentPart(type = "text", text = "验证清单"))),
            todoUpdate(1, WorkTodoItem("a", "验证新步骤", "pending", "")),
        )
        show(AgentUiState(activeSessionId = "test", events = events))
        val card = rule.onNodeWithTag("agent.todos.work")
        val detail = rule.onNodeWithText("验证新步骤")
        detail.assertIsDisplayed().performTouchInput { click() }
        card.assert(SemanticsMatcher.expectValue(SemanticsProperties.StateDescription, "已展开"))
        detail.assertIsDisplayed()
        rule.onNode(isDialog()).assertDoesNotExist()
        input.assertIsDisplayed()
        card.performClick()
        card.assert(SemanticsMatcher.expectValue(SemanticsProperties.StateDescription, "已收起"))
        detail.assertDoesNotExist()
        card.performClick()
        detail.assertIsDisplayed()
    }

    @Test fun latestTodoStaysOpenAndEarlierSnapshotFoldsIntoActivity() {
        val completed = WorkTodoItem("a", "准备输入", "completed", "")
        val active = WorkTodoItem("b", "运行验证", "in_progress", "")
        val blocked = WorkTodoItem("c", "构建产物", "blocked", "缺少输入文件")
        val first = todoUpdate(1, completed, active, blocked, workId = null)
        val state = mutableStateOf(AgentUiState(activeSessionId = "test", events = listOf(first)))
        show { state.value }

        val card = rule.onNodeWithTag("agent.todos.reply-0")
        card.assertTextContains("任务清单 1/3 · 阻塞 · 构建产物：缺少输入文件")
        rule.onNodeWithText("构建产物").assertIsDisplayed()
        rule.onNodeWithText("缺少输入文件").assertIsDisplayed()

        val finished = todoUpdate(2, completed, active.copy(status = "completed"),
            blocked.copy(status = "cancelled", reason = "本轮跳过"), workId = null)
        val checkpoint = AgentEvent(id = "checkpoint", invocationId = "turn",
            parts = listOf(AgentPart(type = "text", text = "继续验证")))
        rule.runOnIdle {
            state.value = state.value.copy(events = listOf(first, checkpoint, finished))
        }
        rule.onNodeWithText("已结束 · 2 完成 · 1 取消", substring = true)
            .assert(SemanticsMatcher.expectValue(SemanticsProperties.StateDescription, "已展开"))
        rule.onNodeWithText("取消").assertIsDisplayed()
        rule.onNodeWithText("本轮跳过").assertIsDisplayed()
        rule.onNodeWithText("更新任务清单", substring = true).assertDoesNotExist()
        rule.onNodeWithText("缺少输入文件").assertDoesNotExist()
        rule.onNodeWithText("执行过程 · 任务清单").performScrollTo().performClick()
        rule.onNodeWithText("缺少输入文件").assertExists()
    }

    private fun todoUpdate(revision: Int, vararg todos: WorkTodoItem, workId: String? = "work"): AgentEvent {
        val callId = "todo-$revision"
        return AgentEvent(id = callId, invocationId = "turn", parts = listOf(
            AgentPart(type = "tool_call", name = "update_todos", callId = callId, args = buildJsonObject {
                put("todos", JsonArray(todos.map { todo ->
                    buildJsonObject {
                        put("id", todo.id)
                        put("content", todo.content)
                        put("status", todo.status)
                        put("reason", todo.reason)
                    }
                }))
            }),
            AgentPart(type = "tool_result", name = "update_todos", callId = callId, result = buildJsonObject {
                if (workId != null) {
                    put("work_id", workId)
                    put("revision", revision)
                } else {
                    put("count", todos.size)
                    put("completed", todos.count { it.status == "completed" })
                    put("active", todos.any { it.status != "completed" && it.status != "cancelled" })
                }
            }),
        ))
    }

    @Test fun planCardOpensAndAllowsReviseOrExecute() {
        val events = listOf(
            AgentEvent(author = "user", parts = listOf(AgentPart(type = "text", text = "设计方案"))),
            AgentEvent(invocationId = "turn", parts = listOf(
                AgentPart(type = "tool_call", name = "write_artifact", callId = "1", args = buildJsonObject {
                    put("type", "implementation_plan")
                    put("title", "测试方案")
                    put("content", "正文")
                }),
                AgentPart(type = "tool_result", name = "write_artifact", callId = "1", result = buildJsonObject {
                    put("artifact_id", "doc-1")
                    put("revision", 1)
                }),
            )),
        )
        show(AgentUiState(activeSessionId = "test", events = events))
        rule.onNodeWithText("审阅 v1", substring = true).assertDoesNotExist()
        rule.onNodeWithText("实施方案 · 测试方案").performClick()
        rule.onNodeWithText("按此方案执行").assertIsEnabled()
        rule.onNodeWithText("提出修改").performClick()
        rule.waitForIdle()
        input.assertIsFocused()
        plus.performClick()
        plan.assertIsNotSelected()
        rule.onNodeWithText("审阅 v1", substring = true).assertDoesNotExist()
    }

    @Test fun headerTargetAndProjectShareSingleRow() {
        val longTarget = TukaTarget(
            id = "long-target",
            name = "Very Long Mac Mini Studio Development Instance Name",
            baseUrl = "https://example.com",
            token = "a".repeat(32),
        )
        val longProject = AgentProject(
            id = "proj-1",
            name = "very-long-monorepo-workspace-project-name",
        )
        val state = mutableStateOf(
            AgentUiState(
                activeTarget = longTarget,
                targets = listOf(longTarget),
                projects = listOf(longProject),
                selectedProjectId = longProject.id,
            ),
        )
        show { state.value }
        rule.onNodeWithTag("agent.targetSelector").assertIsDisplayed()
        rule.onNodeWithTag("agent.projectBadge").assertDoesNotExist()

        rule.runOnIdle {
            state.value = state.value.copy(
                activeSessionId = "session-1",
                events = listOf(AgentEvent(author = "user", parts = listOf(AgentPart(type = "text", text = "你好")))),
            )
        }
        val targetBounds = rule.onNodeWithTag("agent.targetSelector").assertIsDisplayed().getUnclippedBoundsInRoot()
        val projectBounds = rule.onNodeWithTag("agent.projectBadge").assertIsDisplayed().getUnclippedBoundsInRoot()
        assertTrue("target should sit to the left of project", targetBounds.right <= projectBounds.left)
        assertTrue(
            "target and project should align on the same row",
            targetBounds.top < projectBounds.bottom && projectBounds.top < targetBounds.bottom,
        )
        assertTrue("project should keep visible width under long target name", projectBounds.right > projectBounds.left)
    }
}
