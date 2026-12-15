package com.anonymous.stocknative.nativeapp.feature.agent

import com.anonymous.stocknative.nativeapp.core.agent.AgentChatModel
import com.anonymous.stocknative.nativeapp.core.agent.AgentEvent
import com.anonymous.stocknative.nativeapp.core.agent.AgentModelInfo
import com.anonymous.stocknative.nativeapp.core.agent.AgentModelOption
import com.anonymous.stocknative.nativeapp.core.agent.AgentProviderCatalogResponse
import com.anonymous.stocknative.nativeapp.core.agent.DEFAULT_PROJECT_NAME
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AgentModelUiStateTest {
    @Test
    fun openCodeImagesFollowTheSessionModel() {
        val state = AgentUiState(
            selectedModel = "opencode-go",
            defaultChatModels = mapOf("opencode-go" to AgentChatModel("flash", "high")),
            modelCatalog = AgentProviderCatalogResponse(
                source = "opencode-go",
                models = listOf(
                    AgentModelOption("flash", supportsImages = true),
                    AgentModelOption("text", supportsImages = false),
                ),
            ),
        )
        assertTrue(state.supportsImages("opencode-go"))
        assertFalse(state.copy(sessionChatModel = AgentChatModel("text", "auto")).supportsImages("opencode-go"))
    }

    @Test
    fun attachmentMenuUsesCatalogBeforeProviderDefaults() {
        val state = AgentUiState(modelInfos = listOf(
            AgentModelInfo("openai", supportsImages = false, supportsFiles = false),
        ))
        assertFalse(state.supportsImages("openai"))
        assertFalse(state.supportsFiles("openai"))
        assertTrue(state.supportsImages("deepseek"))
        assertFalse(state.supportsFiles("deepseek"))
        assertTrue(state.supportsFiles("gemini"))
    }

    @Test
    fun `selector stays hidden until model settings are initialized`() {
        val state = AgentUiState(modelSettingsLoading = true)

        assertFalse(state.showModelDropdown)
        assertFalse(state.modelSelectorEnabled)
    }

    @Test
    fun `background refresh keeps dropdown visible but temporarily disables it`() {
        val state = AgentUiState(
            modelSettingsInitialized = true,
            modelSettingsLoading = true,
        )

        assertTrue(state.showModelDropdown)
        assertFalse(state.modelSelectorEnabled)
    }

    @Test
    fun `existing conversation never shows model dropdown`() {
        val state = AgentUiState(
            events = listOf(AgentEvent()),
            modelSettingsInitialized = true,
        )

        assertFalse(state.showModelDropdown)
        assertFalse(state.modelSelectorEnabled)
    }

    @Test
    fun `new conversation can edit project while existing conversation is locked`() {
        val draft = AgentUiState(
            modelSettingsInitialized = true,
            selectedProjectId = "p1",
            selectedProjectName = "tuka",
        )
        assertTrue(draft.projectEditable)
        assertEquals("p1", draft.composerProjectId)
        assertEquals("tuka", draft.composerProjectFallbackName)

        val existing = AgentUiState(
            events = listOf(AgentEvent()),
            sessions = listOf(
                com.anonymous.stocknative.nativeapp.core.agent.ChatSession(
                    id = "s1",
                    title = "对话",
                    projectId = "p2",
                ),
            ),
            activeSessionId = "s1",
            selectedProjectId = "p1",
            selectedProjectName = "tuka",
        )
        assertFalse(existing.projectEditable)
        assertEquals("p2", existing.composerProjectId)
        assertEquals("", existing.composerProjectFallbackName)
        assertEquals(DEFAULT_PROJECT_NAME, AgentUiState().composerProjectId.ifBlank { DEFAULT_PROJECT_NAME })
    }

    @Test
    fun `targetOfflineOrAuthError reflects offline and auth error connection states`() {
        assertTrue(AgentUiState(connectionState = TukaConnectionState.OFFLINE).targetOfflineOrAuthError)
        assertTrue(AgentUiState(connectionState = TukaConnectionState.AUTH_ERROR).targetOfflineOrAuthError)
        assertFalse(AgentUiState(connectionState = TukaConnectionState.CHECKING).targetOfflineOrAuthError)
        assertFalse(AgentUiState(connectionState = TukaConnectionState.ONLINE).targetOfflineOrAuthError)
    }
}
