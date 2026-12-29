package com.arloor.tuka.feature.modelsettings

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ArrowDownward
import androidx.compose.material.icons.filled.ArrowUpward
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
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
    SettingsPage(
        id = "webSearch.editor",
        title = "联网搜索",
        vm = vm,
        state = state,
        back = back,
        dirty = draft != null,
        undo = { draft = null },
        preview = summary.notice,
        save = {
            vm.save(buildJsonObject {
                putJsonObject("webSearch") {
                    putJsonArray("sources") {
                        sources.forEach { source -> addJsonObject { put("id", source.id); put("enabled", source.enabled) } }
                    }
                }
            })
        },
        actions = {
            val headerTone = when {
                summary.pendingChange -> Warning
                SearchRole.ActiveNow in summary.rows -> Success
                else -> TextMuted
            }
            Badge(summary.header, headerTone, showDot = headerTone != TextMuted)
        },
    ) {
        if (view.legacy.isNotEmpty() || !view.unified) {
            Panel("search.migrate", warning = true) {
                Hint(
                    if (view.legacy.isEmpty()) "当前使用旧版策略，保存后将统一联网搜索顺序。"
                    else "DeepSeek 和 OpenCode Go 的旧版策略不同，请选择统一的优先级。",
                    Warning,
                )
                @OptIn(ExperimentalLayoutApi::class)
                FlowRow(horizontalArrangement = Arrangement.spacedBy(SpacingSm), verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
                    view.legacy.forEach { (id, policy) ->
                        OutlineChipButton("search.adopt.$id", "采用 ${agentModelLabel(id)}", tone = Primary, borderColor = Primary.copy(alpha = 0.35f)) {
                            change(policy.sources, true)
                        }
                    }
                    if (view.legacy.isNotEmpty() || sources != defaultSearchSources()) {
                        OutlineChipButton(
                            "search.defaults",
                            if (view.legacy.isEmpty()) "恢复默认顺序" else "采用默认顺序",
                            tone = TextPrimary,
                        ) { change(defaultSearchSources(), true) }
                    }
                }
            }
        }

        Hint("DeepSeek、OpenCode Go 和未启用服务端搜索的三方连接共用。按优先级使用首个已启用且已配置的来源。", TextSubtle)

        Column(verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
            sources.forEachIndexed { index, source ->
                val role = summary.rows[index]
                val id = source.id
                val rankBg = when (role) {
                    SearchRole.ActiveNow -> Success.copy(alpha = 0.16f)
                    SearchRole.ActiveAfterSave -> Warning.copy(alpha = 0.18f)
                    else -> CardVariant
                }
                val rankFg = when (role) {
                    SearchRole.ActiveNow -> Success
                    SearchRole.ActiveAfterSave -> Warning
                    else -> TextMuted
                }
                Panel("search.$id", warning = role == SearchRole.ActiveAfterSave, active = role == SearchRole.ActiveNow) {
                    Row(
                        Modifier.fillMaxWidth().alpha(if (source.enabled) 1f else 0.58f),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(SpacingSm),
                    ) {
                        TukaSwitch(
                            checked = source.enabled,
                            onCheckedChange = { enabled ->
                                change(sources.map { if (it.id == id) it.copy(enabled = enabled) else it })
                            },
                            modifier = Modifier.tag("search.$id.enabled"),
                        )
                        Box(
                            modifier = Modifier.size(22.dp).clip(CircleShape).background(rankBg)
                                .border(0.75.dp, rankFg.copy(alpha = 0.35f), CircleShape),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text("${index + 1}", style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.Bold, color = rankFg)
                        }
                        BrandBadge(if (id == "deepseek_native") "deepseek" else id, size = 30.dp, iconSize = 16.dp)
                        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            Text(
                                searchName(id),
                                style = MaterialTheme.typography.bodyMedium,
                                fontWeight = if (role == SearchRole.ActiveNow || role == SearchRole.ActiveAfterSave) FontWeight.SemiBold else FontWeight.Medium,
                                color = TextPrimary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            Badge(
                                text = role.label,
                                color = when (role) {
                                    SearchRole.ActiveNow -> Success
                                    SearchRole.ActiveAfterSave -> Warning
                                    else -> TextMuted
                                },
                                showDot = role == SearchRole.ActiveNow || role == SearchRole.ActiveAfterSave,
                            )
                        }
                        Row {
                            IconButton({ move(index, index - 1) }, Modifier.size(36.dp).tag("search.$id.up"), enabled = index > 0) {
                                Icon(Icons.Default.ArrowUpward, "上移", modifier = Modifier.size(18.dp))
                            }
                            IconButton({ move(index, index + 1) }, Modifier.size(36.dp).tag("search.$id.down"), enabled = index < sources.lastIndex) {
                                Icon(Icons.Default.ArrowDownward, "下移", modifier = Modifier.size(18.dp))
                            }
                        }
                    }
                }
            }
        }
    }
}
