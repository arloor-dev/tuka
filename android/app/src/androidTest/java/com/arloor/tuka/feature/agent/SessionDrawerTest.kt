package com.arloor.tuka.feature.agent

import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import com.arloor.tuka.core.agent.ChatSession
import com.arloor.tuka.core.agent.SessionListResponse
import com.arloor.tuka.ui.TukaTheme
import org.junit.Rule
import org.junit.Test

class SessionDrawerTest {
    @get:Rule val rule = createComposeRule()

    @Test fun showsRunningRowsBeforeSelectionAndTracksRunChanges() {
        val initial = AgentUiState()
        val state = mutableStateOf(
            initial.copy(targets = listOf(initial.activeTarget)).withSessionPage(
                SessionListResponse(
                    sessions = listOf(
                        ChatSession("a", title = "First", running = true),
                        ChatSession("b", title = "Second", running = false),
                    ),
                ),
            ),
        )
        rule.setContent {
            TukaTheme {
                AgentSessionDrawer(
                    uiState = state.value, drawerVisible = true,
                    onNewChat = {}, onRefresh = {}, onRetryConnection = {}, onOpenTargetManager = {},
                    onLoadMore = {}, onQueryChange = {}, onStarredOnlyChange = {},
                    onSelect = { error("Unexpected selection") }, onRename = {}, onDelete = {}, onToggleStarred = {},
                )
            }
        }
        val first = rule.onNodeWithTag("agent.session.running.a", useUnmergedTree = true)
        val second = rule.onNodeWithTag("agent.session.running.b", useUnmergedTree = true)
        first.assertIsDisplayed()
        second.assertDoesNotExist()
        rule.runOnIdle { state.value = state.value.withRemoteRun("a", false).withRemoteRun("b", true) }
        first.assertDoesNotExist()
        second.assertIsDisplayed()
        rule.runOnIdle { state.value = state.value.copy(waitingSessionIds = setOf("a", "b")) }
        val waitingA = rule.onNodeWithTag("agent.session.waiting.a", useUnmergedTree = true)
        val waitingB = rule.onNodeWithTag("agent.session.waiting.b", useUnmergedTree = true)
        waitingA.assertIsDisplayed() // parked, no active run
        waitingB.assertIsDisplayed() // pending while a sibling tool is still running
        second.assertDoesNotExist()
        rule.runOnIdle { state.value = state.value.copy(waitingSessionIds = emptySet()) }
        waitingA.assertDoesNotExist()
        waitingB.assertDoesNotExist()
        second.assertIsDisplayed()
    }
}
