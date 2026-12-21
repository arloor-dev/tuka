package com.anonymous.stocknative.nativeapp.feature.agent

import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import com.anonymous.stocknative.nativeapp.core.agent.ChatSession
import com.anonymous.stocknative.nativeapp.core.agent.SessionListResponse
import com.anonymous.stocknative.nativeapp.ui.StockNativeTheme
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
            StockNativeTheme {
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
    }
}
