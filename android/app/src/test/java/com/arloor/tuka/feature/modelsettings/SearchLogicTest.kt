package com.arloor.tuka.feature.modelsettings

import com.arloor.tuka.core.agent.SearchView
import org.junit.Assert.*
import org.junit.Test

class SearchLogicTest {
    private val sources = defaultSearchSources()
    private val view = SearchView(sources, "deepseek_native", true, listOf("deepseek_native", "openai", "gemini"))
    private val disabled = sources.map { it.copy(enabled = false) }

    @Test fun clean() {
        val summary = computeSearchPanelSummary(view)
        assertFalse(summary.pendingChange)
        assertEquals(listOf(SearchRole.ActiveNow, SearchRole.Standby, SearchRole.Standby, SearchRole.Unconfigured), summary.rows)
        assertNull(summary.notice)
    }

    @Test fun disableActive() {
        val summary = computeSearchPanelSummary(view, disabled.take(1) + sources.drop(1))
        assertEquals(SearchRole.Disabling, summary.rows[0])
        assertEquals(SearchRole.ActiveAfterSave, summary.rows[1])
        assertTrue(summary.notice!!.contains("切换为「OpenAI」"))
    }

    @Test fun standbySwap() {
        val reordered = listOf(sources[0], sources[2], sources[1], sources[3])
        val summary = computeSearchPanelSummary(view, reordered)
        assertTrue(summary.pendingChange)
        assertEquals(SearchRole.ActiveNow, summary.rows.first())
        assertTrue(summary.header.contains("仍使用"))
        assertEquals(SearchRole.ActiveAfterSave, computeSearchPanelSummary(view.copy(unified = false), reordered).rows.first())
    }

    @Test fun unrelatedCredentialEdit() {
        val summary = computeSearchPanelSummary(view, credentials = mapOf("grok" to SearchCredential(true, true)))
        assertTrue(summary.pendingChange)
        assertEquals(SearchRole.ActiveNow, summary.rows.first())
        assertEquals(SearchRole.Standby, summary.rows.last())
        assertTrue(summary.notice!!.contains("模型凭据"))
        assertFalse(computeSearchPanelSummary(view, credentials = mapOf("openai" to SearchCredential(true, true))).pendingChange)
    }

    @Test fun newCredentialWins() {
        val summary = computeSearchPanelSummary(view.copy(active = "openai", available = listOf("openai")),
            credentials = mapOf("deepseek_native" to SearchCredential(true, true)))
        assertEquals(SearchRole.ActiveAfterSave, summary.rows.first())
        assertEquals(SearchRole.Previous, summary.rows[1])
        assertTrue(summary.header.contains("将生效"))
    }

    @Test fun disableAllAndNoCredentials() {
        val summary = computeSearchPanelSummary(view, disabled)
        assertTrue(summary.header.contains("将无可用来源"))
        assertTrue(summary.notice!!.contains("普通对话不受影响"))
        val empty = computeSearchPanelSummary(SearchView(sources))
        assertEquals("无可用来源", empty.header)
        assertNotNull(empty.notice)
        val legacy = computeSearchPanelSummary(SearchView(sources), credentials = mapOf("openai" to SearchCredential(true)))
        assertEquals(SearchRole.ActiveNow, legacy.rows[1])
    }
}
