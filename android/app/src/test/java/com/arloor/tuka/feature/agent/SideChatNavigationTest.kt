package com.arloor.tuka.feature.agent

import com.arloor.tuka.core.agent.*
import org.junit.Assert.*
import org.junit.Test

class SideChatNavigationTest {
    @Test fun neverForkNestedOrLegacySessions() {
        val features = TukaCapabilitiesFeatures(sideChatsV1 = true, sessionRunsV1 = true)
        val parent = AgentUiState(activeSessionId = "main", capabilities = TukaCapabilitiesResponse(features = features))
        assertTrue(parent.canCreateSideChat)
        assertFalse(parent.copy(sideParent = "root").canCreateSideChat)
        assertFalse(parent.copy(activeSessionId = null).canCreateSideChat)
        assertFalse(parent.copy(capabilities = TukaCapabilitiesResponse(features = features.copy(sessionRunsV1 = false))).canCreateSideChat)
    }

    @Test fun sideChatDraftLocksProviderAndResolvesParentTitle() {
        val mainSession = ChatSession(id = "main", title = "主对话标题")
        val sideDraft = AgentUiState(
            activeSessionId = null,
            sideParent = "main",
            sessions = listOf(mainSession),
        )
        assertFalse(sideDraft.modelEditable)
        assertFalse(sideDraft.projectEditable)
        assertEquals("主对话标题", sideDraft.activeSideParentTitle)
    }

    @Test fun localizedQueueAndPauseLabels() {
        assertEquals("手动暂停", formatPauseReason("manual"))
        assertEquals("已停止", formatPauseReason("stopped"))
        assertEquals("服务重启", formatPauseReason("restart"))
        assertEquals("", formatPauseReason(""))
        assertEquals("客户端", formatQueueOrigin("client"))
        assertEquals("飞书", formatQueueOrigin("feishu"))
        assertEquals("目标模型上下文不足", formatQueueErrorCode("model_switch_context_exceeded"))
    }
}
