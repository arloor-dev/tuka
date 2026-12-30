package com.arloor.tuka.feature.agent

import android.view.View
import android.view.inputmethod.EditorInfo
import androidx.compose.ui.platform.LocalView
import androidx.test.platform.app.InstrumentationRegistry
import com.arloor.tuka.core.agent.AgentRepository
import com.arloor.tuka.core.agent.TukaTargetStore
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.Json
import okhttp3.OkHttpClient
import org.junit.Assume.assumeTrue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createComposeRule
import com.arloor.tuka.core.agent.AgentEvent
import com.arloor.tuka.core.agent.AgentPendingQuestion
import com.arloor.tuka.core.agent.AgentQuestionItem
import com.arloor.tuka.core.agent.AgentPart
import com.arloor.tuka.core.agent.AgentProject
import com.arloor.tuka.core.agent.TukaCapabilitiesFeatures
import com.arloor.tuka.core.agent.TukaCapabilitiesResponse
import com.arloor.tuka.core.agent.TukaTarget
import com.arloor.tuka.ui.TukaTheme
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
    private lateinit var host: View
    private var picked = ""

    private fun show(state: AgentUiState) = show { state }

    private fun show(
        sideAction: (String, String, String) -> Unit = { _, _, _ -> },
        state: () -> AgentUiState,
    ) {
        rule.setContent {
            host = LocalView.current
            TukaTheme {
                AgentChatContent(
                    // Exercise chat, not the empty-target onboarding screen.
                    uiState = state().let { if (it.targets.isEmpty()) it.copy(targets = listOf(it.activeTarget)) else it },
                    sideAction = sideAction,
                    onOpenDrawer = {}, onOpenTargetManager = {}, onRetryConnection = {},
                    onNewChat = {}, onConsumePendingPrompt = {}, onSend = { _, _ -> error("unexpected send") },
                    onStop = {},
                    onRollback = { _, _ -> }, onDismissError = {}, onSelectModel = {}, onSelectProject = {},
                    onAttachImage = { picked = "image" }, onPasteImages = {},
                    onAttachFile = { picked = "file" }, onAttachCamera = { picked = "camera" },
                    onCompact = { picked = "compact" },
                    onRemoveImage = {}, onRemoveFile = {}, onOpenFile = { _, _, _ -> },
                    onAnswerQuestion = { picked = it.single().customText }, onDismissQuestion = {}, onBeginQueuedMessageEdit = {},
                    onCancelQueuedMessageEdit = {}, onUpdateQueuedMessage = { _, _ -> }, onDeleteQueuedMessage = {},
                )
            }
        }
    }

    @Test fun longReplyVirtualizesAndPreservesTheLastQuestionAndFooter() {
        val answer = (1..36).joinToString("\n\n") { "**段落 $it** " + "内容".repeat(80) }
        val events = (1..20).flatMap { n -> listOf(
            AgentEvent(id = "u$n", author = "user", parts = listOf(AgentPart("text", "问题 $n"))),
            AgentEvent(id = "a$n", parts = listOf(AgentPart("text", answer))),
        ) }
        show(AgentUiState(activeSessionId = "long", events = events))
        val list = rule.onNodeWithTag("agent.timeline")
        rule.waitUntil(10_000) {
            list.fetchSemanticsNode().config[SemanticsProperties.IndexForKey]("block:33:msg:a20") >= 0
        }
        rule.onNodeWithText("问题 20", substring = true).assertIsDisplayed()
        val copy = rule.onNodeWithContentDescription("复制回复内容", useUnmergedTree = true)
        list.performScrollToKey("block:12:msg:a20")
        copy.assertDoesNotExist()
        list.performScrollToKey("block:33:msg:a20")
        copy.performScrollTo().assertIsDisplayed()
        list.performScrollToKey("user:u1")
        rule.onNode(hasText("问题 1") and hasAnyAncestor(hasTestTag("agent.timeline"))).assertIsDisplayed()
    }

    @Test fun slicedTableCopiesAllRowsAndRestoresTheVisibleSliceAfterSwitching() {
        val table = "|编号|B|C|D|E|F|\n|---|---|---|---|---|---|\n" +
            (1..100).joinToString("\n") { "|行$it|b|c|d|e|末列$it|" }
        val conversation = AgentUiState(activeSessionId = "tables", events = (1..20).flatMap { n -> listOf(
            AgentEvent(id = "u$n", author = "user", parts = listOf(AgentPart("text", "问题 $n"))),
            AgentEvent(id = "a$n", parts = listOf(AgentPart("text", table))),
        ) })
        val state = mutableStateOf(conversation)
        show { state.value }
        val list = rule.onNodeWithTag("agent.timeline")
        fun awaitText(text: String) = rule.waitUntil(10_000) {
            rule.onAllNodesWithText(text, useUnmergedTree = true).fetchSemanticsNodes().any { it.boundsInRoot.height > 0 }
        }
        awaitText("问题 20")
        rule.onNodeWithText("编号", useUnmergedTree = true).assertIsDisplayed()
        rule.onNodeWithContentDescription("复制表格").performClick()
        rule.runOnIdle {
            val context = InstrumentationRegistry.getInstrumentation().targetContext
            val clipboard = context.getSystemService(android.content.ClipboardManager::class.java)
            val copied = clipboard.primaryClip!!.getItemAt(0).text.toString()
            assertTrue(copied.contains("行1") && copied.contains("末列100"))
        }
        list.performScrollToKey("msg:a20")
        rule.onNode(
            SemanticsMatcher.keyIsDefined(SemanticsProperties.HorizontalScrollAxisRange) and
                hasAnyDescendant(hasText("行1")), useUnmergedTree = true,
        ).performSemanticsAction(androidx.compose.ui.semantics.SemanticsActions.ScrollBy) { it(3000f, 0f) }
        rule.waitForIdle()
        list.performScrollToKey("table:0:96:msg:a20")
        rule.onNodeWithText("末列100", useUnmergedTree = true).assertIsDisplayed()
        rule.onNodeWithContentDescription("复制表格").assertDoesNotExist()
        list.performScrollToKey("table:0:48:msg:a20")
        awaitText("末列49")
        rule.runOnIdle { state.value = AgentUiState(activeSessionId = "other", events = conversation.events.take(1)) }
        awaitText("问题 1")
        rule.runOnIdle { state.value = conversation }
        awaitText("行49")
        rule.onNodeWithText("行49", useUnmergedTree = true).assertIsDisplayed()
    }

    @Test fun restoredQuestionCanBeAnsweredWithoutAnActiveRun() {
        val target = TukaTarget(id = "fixture", name = "Fixture", baseUrl = "http://127.0.0.1", token = "")
        show(AgentUiState(targets = listOf(target), activeTarget = target, activeSessionId = "s", pendingQuestion = AgentPendingQuestion(
            requestId = "persisted-question", sessionId = "s",
            questions = listOf(AgentQuestionItem(id = "q1", question = "Which report?")),
        )))
        rule.onNodeWithTag("agent.askUser.card").assertIsDisplayed()
        rule.onNodeWithTag("agent.askUser.custom.0").performTextInput("team")
        rule.onNodeWithTag("agent.askUser.submit").performClick()
        rule.runOnIdle { assertEquals("team", picked) }
    }

    @Test fun answerQuestionFromRestartedFixture() {
        val port = InstrumentationRegistry.getArguments().getString("hitlPort")?.toIntOrNull()
        assumeTrue("requires isolated cross-client question fixture", port != null && port in 1..65535)
        val json = Json { ignoreUnknownKeys = true }
        // Use separate test preferences; never select a target in the user's store.
        val fixtureContext = object : android.content.ContextWrapper(InstrumentationRegistry.getInstrumentation().targetContext) {
            override fun getApplicationContext(): android.content.Context = this
            override fun getSharedPreferences(name: String, mode: Int): android.content.SharedPreferences =
                baseContext.getSharedPreferences("hitl_fixture_$name", mode)
        }
        val store = TukaTargetStore(fixtureContext, json)
        val target = store.upsertTarget("fixture", "http://127.0.0.1:$port", "q".repeat(32))
        val repo = AgentRepository(OkHttpClient(), json, store)
        val pending = runBlocking { repo.listPendingQuestions().single() }
        val detail = runBlocking { repo.getSession(pending.sessionId) }
        assertTrue(!detail.running && detail.pendingQuestion?.requestId == pending.requestId)
        var submitted = emptyList<com.arloor.tuka.core.agent.AgentQuestionAnswer>()
        rule.setContent { TukaTheme { AskUserPanel(pending, false, null, { submitted = it }, {}) } }
        rule.onNodeWithTag("agent.askUser.custom.0").performTextInput("android-fixture-choice")
        rule.onNodeWithTag("agent.askUser.submit").performClick()
        rule.runOnIdle { assertEquals("android-fixture-choice", submitted.single().customText) }
        runBlocking { repo.answerQuestion(pending.sessionId, pending.requestId, "answered", submitted) }
        store.deleteTarget(target.id)
    }

    @Test fun imeCommitsStayWithTheVisibleConversation() {
        val main = AgentUiState(
            activeSessionId = "main",
            capabilities = TukaCapabilitiesResponse(
                features = TukaCapabilitiesFeatures(sessionRunsV1 = true, sideChatsV1 = true),
            ),
        )
        val sideDraft = AgentUiState(sideParent = "main")
        val side = sideDraft.copy(activeSessionId = "side")
        val other = AgentUiState(activeSessionId = "other")
        val state = mutableStateOf(main)
        show(sideAction = { action, _, _ ->
            if (action == "new") state.value = sideDraft
            if (action == "back") state.value = main
        }) { state.value }

        fun commit(text: String) {
            input.performClick().assertIsFocused()
            // Semantics text actions bypass the IME connection that can outlive a draft switch.
            rule.runOnIdle {
                val ime = checkNotNull(host.onCreateInputConnection(EditorInfo()))
                ime.setComposingText("pin", 1)
                ime.commitText(text, 1)
            }
        }

        commit("主会话")
        input.assertTextEquals("主会话")
        // Switch while the modal sheet owns window focus, as in the actual side chat flow.
        rule.onNodeWithTag("agent.side.list").performClick()
        rule.waitUntil(5_000) { !host.hasWindowFocus() }
        rule.onNodeWithTag("agent.side.new").performClick()
        rule.waitUntil(5_000) { host.hasWindowFocus() }
        commit("新侧边")
        input.assertTextEquals("新侧边")
        rule.onNodeWithTag("agent.side.back").performClick()
        input.assertTextEquals("主会话")

        rule.runOnIdle { state.value = side }
        commit("已有侧边")
        input.assertTextEquals("已有侧边")
        rule.runOnIdle { state.value = other }
        commit("其他会话")
        input.assertTextEquals("其他会话")
        rule.runOnIdle { state.value = main }
        input.assertTextEquals("主会话")
        rule.runOnIdle { state.value = sideDraft }
        input.assertTextEquals("新侧边")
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
