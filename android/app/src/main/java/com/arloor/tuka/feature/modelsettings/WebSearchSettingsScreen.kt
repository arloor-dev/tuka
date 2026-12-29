package com.arloor.tuka.feature.modelsettings

import androidx.compose.foundation.layout.*
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowDownward
import androidx.compose.material.icons.filled.ArrowUpward
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.unit.dp
import com.arloor.tuka.core.agent.SearchSource
import com.arloor.tuka.core.agent.agentModelLabel
import com.arloor.tuka.ui.*
import kotlinx.serialization.json.*

@Composable
internal fun WebSearchSettingsScreen(vm: ModelSettingsViewModel, state: ModelSettingsState, back: () -> Unit) {
    val view = state.settings?.webSearch ?: return
    var draft by remember(view) { mutableStateOf<List<SearchSource>?>(null) }
    val sources = draft ?: view.sources
    val summary = computeSearchPanelSummary(view, draft, state.searchCredentials)
    fun change(next: List<SearchSource>, migrate: Boolean = false) {
        draft = next.takeIf { migrate || it != view.sources }
    }
    fun move(from: Int, to: Int) {
        change(sources.toMutableList().apply { add(to, removeAt(from)) })
    }
    SettingsPage("webSearch.editor", "联网搜索", vm, state, back, draft != null,
        undo = { draft = null }, preview = summary.notice,
        save = { vm.save(buildJsonObject {
            putJsonObject("webSearch") {
                putJsonArray("sources") {
                    sources.forEach { source -> addJsonObject { put("id", source.id); put("enabled", source.enabled) } }
                }
            }
        }) },
        actions = {
            Badge(summary.header, when {
                summary.pendingChange -> Warning
                SearchRole.ActiveNow in summary.rows -> Success
                else -> TextMuted
            })
        }) {
        if (view.legacy.isNotEmpty() || !view.unified) {
            Panel("search.migrate", warning = true) {
                Hint(if (view.legacy.isEmpty()) "当前使用旧版策略，保存后将统一联网搜索顺序。"
                    else "DeepSeek 和 OpenCode Go 的旧版策略不同，请选择统一的优先级。", Warning)
                @OptIn(ExperimentalLayoutApi::class)
                FlowRow(horizontalArrangement = Arrangement.spacedBy(SpacingXs)) {
                    view.legacy.forEach { (id, policy) ->
                        Action("search.adopt.$id", "采用 ${agentModelLabel(id)}") { change(policy.sources, true) }
                    }
                    if (view.legacy.isNotEmpty() || sources != defaultSearchSources()) {
                        Action("search.defaults", if (view.legacy.isEmpty()) "恢复默认顺序（自动顺延）" else "采用默认顺序（自动顺延）") {
                            change(defaultSearchSources(), true)
                        }
                    }
                }
            }
        }
        Hint("按优先级使用第一个已启用且已配置的来源。")
        sources.forEachIndexed { index, source ->
            val role = summary.rows[index]
            val id = source.id
            Panel("search.$id", warning = role == SearchRole.ActiveAfterSave, active = role == SearchRole.ActiveNow) {
                Row(Modifier.fillMaxWidth().alpha(if (source.enabled) 1f else 0.60f),
                    verticalAlignment = Alignment.CenterVertically) {
                    Switch(source.enabled, { enabled ->
                        change(sources.map { if (it.id == id) it.copy(enabled = enabled) else it })
                    }, Modifier.tag("search.$id.enabled"))
                    Column(Modifier.weight(1f).padding(horizontal = SpacingSm), verticalArrangement = Arrangement.spacedBy(SpacingXs)) {
                        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(SpacingXs)) {
                            Hint("①②③④".getOrNull(index)?.toString().orEmpty())
                            Logo(if (id == "deepseek_native") "deepseek" else id)
                            Heading(searchName(id))
                        }
                        Badge(role.label, when (role) {
                            SearchRole.ActiveNow -> Success
                            SearchRole.ActiveAfterSave -> Warning
                            else -> TextMuted
                        })
                    }
                    IconButton({ move(index, index - 1) }, Modifier.size(40.dp).tag("search.$id.up"), enabled = index > 0) {
                        Icon(Icons.Default.ArrowUpward, "上移")
                    }
                    IconButton({ move(index, index + 1) }, Modifier.size(40.dp).tag("search.$id.down"), enabled = index < sources.lastIndex) {
                        Icon(Icons.Default.ArrowDownward, "下移")
                    }
                }
            }
        }
    }
}
