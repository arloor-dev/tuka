package com.arloor.tuka.feature.modelsettings

import com.arloor.tuka.core.agent.SearchSource
import com.arloor.tuka.core.agent.SearchView
import com.arloor.tuka.core.agent.agentModelLabel

internal fun defaultSearchSources() = listOf("deepseek_native", "openai", "gemini", "grok").map { SearchSource(it, true) }
internal fun searchName(id: String) = if (id == "deepseek_native") "DeepSeek 独立搜索" else agentModelLabel(id)

internal data class SearchCredential(val configured: Boolean, val dirty: Boolean = false)
internal enum class SearchRole(val label: String) {
    ActiveNow("当前生效"), ActiveAfterSave("保存后生效"), Standby("已配置 · 备用"),
    Previous("备用 · 保存前仍生效"), Unconfigured("未配置 · 自动顺延"),
    Disabled("已禁用"), Disabling("已禁用 · 保存前仍生效"),
}

internal data class SearchPanelSummary(
    val header: String, val pendingChange: Boolean, val rows: List<SearchRole>, val notice: String?,
)

internal fun computeSearchPanelSummary(
    view: SearchView,
    draft: List<SearchSource>? = null,
    credentials: Map<String, SearchCredential> = emptyMap(),
): SearchPanelSummary {
    val sources = draft ?: view.sources
    fun saved(id: String) = view.available?.contains(id)
        ?: (view.active == id || credentials[id]?.let { !it.dirty && it.configured } == true)
    fun next(id: String): Boolean {
        val credential = credentials[id]
        if (credential?.dirty == true) return credential.configured
        return view.available?.contains(id) ?: (credential?.configured == true)
    }
    val oldId = view.active.takeIf(String::isNotBlank) ?: if (view.available == null) {
        view.sources.find { it.enabled && saved(it.id) }?.id
    } else null
    val nextId = sources.find { it.enabled && next(it.id) }?.id
    val changed = oldId != nextId
    val pending = draft != null || changed || sources.any { saved(it.id) != next(it.id) }
    val winnerPending = changed || (draft != null && !view.unified)
    val old = oldId?.let(::searchName)
    val new = nextId?.let(::searchName)
    val header = when {
        !pending -> if (new == null) "无可用来源" else "当前生效：$new"
        new == null -> "未保存 · 将无可用来源"
        winnerPending -> "未保存 · 将生效：$new"
        else -> "未保存 · 仍使用：$new"
    }
    val rows = sources.map {
        val wasActive = changed && it.id == oldId
        when {
            it.id == nextId -> if (winnerPending) SearchRole.ActiveAfterSave else SearchRole.ActiveNow
            !it.enabled -> if (wasActive) SearchRole.Disabling else SearchRole.Disabled
            !next(it.id) -> SearchRole.Unconfigured
            wasActive -> SearchRole.Previous
            else -> SearchRole.Standby
        }
    }
    val notice = when {
        !pending && new != null -> null
        !pending -> "当前没有已启用且已配置的联网搜索来源，普通对话不受影响。"
        old == null && new == null -> if (draft != null) "尚未保存，当前没有已启用且已配置的联网搜索来源，普通对话不受影响。"
            else "模型凭据尚未保存，保存后仍无可用联网搜索来源，普通对话不受影响。"
        old == null -> "当前无可用来源，保存后将启用「$new」。"
        new == null -> "当前仍使用「$old」，保存后将无可用搜索来源，普通对话不受影响。"
        changed -> "当前仍使用「$old」，保存后将切换为「$new」。"
        winnerPending -> "保存后将统一联网搜索策略并继续使用「$old」。"
        draft != null -> "排序或开关已修改，保存后仍将使用「$old」。"
        else -> "模型凭据尚未保存，保存后仍将使用「$old」。"
    }
    return SearchPanelSummary(header, pending, rows, notice)
}
