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
}
