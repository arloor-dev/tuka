package com.arloor.tuka.feature.modelsettings

import androidx.compose.foundation.layout.*
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Code
import androidx.compose.material.icons.filled.DesktopWindows
import androidx.compose.material.icons.filled.Public
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import com.arloor.tuka.core.agent.*
import com.arloor.tuka.ui.*

@Composable
internal fun SubagentModelsScreen(vm: ModelSettingsViewModel, state: ModelSettingsState, back: () -> Unit) {
    val saved = state.settings?.subagentModels?.specs() ?: return
    var specs by remember(saved) { mutableStateOf(saved) }
    val connections = state.connections
    SettingsPage(
        id = "subagents.editor",
        title = "子代理模型",
        vm = vm,
        state = state,
        back = back,
        dirty = specs != saved,
        undo = { specs = saved },
        save = { vm.save(subagentPatch(saved, specs)) },
    ) {
        Hint("为编码、浏览器与桌面操控子代理单独指定模型；未指定时沿用当前对话模型，连接不可用时自动回退。", TextSubtle)
        roles.forEach { (role, label) ->
            key(role) {
                val spec = specs.getValue(role)
                val selected = connections.find { it.id == spec.provider }
                val catalog = state.catalogs[spec.provider] ?: CatalogState()
                val warning = roleWarning(role, spec, selected, catalog.data)
                var sheet by remember { mutableStateOf("") }
                val close = { sheet = "" }
                fun update(next: SubagentModelSpec) {
                    specs = specs + (role to next)
                    close()
                }
                LaunchedEffect(selected?.id) {
                    if (selected?.configured == true) vm.catalog(selected.id)
                }
                val roleIcon = when (role) {
                    "coding" -> Icons.Default.Code
                    "browser" -> Icons.Default.Public
                    else -> Icons.Default.DesktopWindows
                }
                val providerLabel = selected?.name ?: when {
                    spec.provider.isBlank() -> "跟随当前对话"
                    spec.provider.startsWith("responses-") -> "已删除连接"
                    else -> agentModelLabel(spec.provider)
                }

                GroupedCard(
                    id = "subagents.$role",
                    borderColor = if (warning != null) WarningBorder else Border,
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth().padding(horizontal = SpacingLg, vertical = 12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(SpacingSm),
                    ) {
                        RoleBadge(roleIcon, tint = if (warning != null) Warning else Primary)
                        Column(Modifier.weight(1f)) {
                            Text(label, style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.SemiBold, color = TextPrimary)
                            Text(
                                "${role}_agent",
                                style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                                color = TextSubtle,
                            )
                        }
                        if (spec.provider.isBlank()) {
                            Badge("跟随对话", TextMuted)
                        } else if (warning != null) {
                            Badge("需注意", Warning)
                        } else {
                            Badge("已指定", Primary)
                        }
                    }
                    GroupDivider(startPadding = 0.dp)
                    KeyValueRow(
                        id = "$role.provider",
                        label = "连接服务商",
                        value = providerLabel,
                        valueColor = if (selected?.configured != true && spec.provider.isNotBlank()) Warning else TextPrimary,
                    ) { sheet = "provider" }

                    if (selected?.configured == true) {
                        if (selected.id != "deepseek") {
                            GroupDivider()
                            KeyValueRow(
                                id = "$role.model",
                                label = "具体模型",
                                value = spec.model.ifBlank { "连接默认 · ${selected.model}" },
                            ) {
                                vm.catalog(selected.id)
                                sheet = "model"
                            }
                        }
                        val default = if (role == "coding") thinkingLevelLabel(selected.level) else "低/自动"
                        GroupDivider()
                        KeyValueRow(
                            id = "$role.thinking",
                            label = "思考强度",
                            value = if (spec.thinkingLevel.isBlank()) "默认 · $default" else agentThinkingLevelLabel(spec.thinkingLevel),
                        ) { sheet = "thinking" }

                        if (sheet == "model") ModelCatalogSheet(
                            catalog, spec.model, "跟随该连接默认（${selected.model}）",
                            close, { vm.catalog(selected.id, true) }, threshold = 20,
                        ) {
                            update(if (spec.model == it) spec else spec.copy(model = it, thinkingLevel = ""))
                        }
                        if (sheet == "thinking") {
                            val option = catalog.data?.option(spec.model.ifBlank { selected.model })
                            val levels = resolveLevelsForSpec(selected, option)
                            SubagentThinkingSheet(
                                default,
                                if (selected.id == "deepseek") levels - "auto" else levels + "auto",
                                spec.thinkingLevel,
                                close,
                            ) { update(spec.copy(thinkingLevel = it)) }
                        }
                    }

                    if (warning != null) {
                        Box(Modifier.padding(horizontal = SpacingMd, vertical = SpacingSm)) {
                            CalloutStrip(
                                text = warning,
                                tone = Warning,
                                actionLabel = if (selected?.configured != true) "重置为跟随" else null,
                                actionTag = "$role.reset",
                                onAction = if (selected?.configured != true) ({ update(SubagentModelSpec()) }) else null,
                            )
                        }
                    }
                }
                if (sheet == "provider") SubagentProviderSheet(connections, spec.provider, close) {
                    update(if (spec.provider == it) spec else SubagentModelSpec(provider = it))
                }
            }
        }
    }
}

@Composable
private fun SubagentProviderSheet(connections: List<Connection>, current: String, close: () -> Unit, choose: (String) -> Unit) {
    Sheet("subagents.providerSheet", "连接服务商", close) {
        SelectableRow("subagents.follow", "跟随当前对话", subtitle = "沿用当前会话模型与连接", selected = current.isBlank()) {
            choose("")
        }
        connections.forEach {
            SelectableRow(
                id = "subagents.provider.${it.id}",
                title = it.name,
                subtitle = if (it.configured) it.model else "未配置",
                logo = it.id,
                enabled = it.configured,
                selected = it.id == current,
            ) { choose(it.id) }
        }
    }
}

@Composable
private fun SubagentThinkingSheet(default: String, levels: List<String>, current: String, close: () -> Unit, choose: (String) -> Unit) {
    Sheet("subagents.thinkingSheet", "思考强度", close) {
        SelectableRow("subagents.level.default", "默认 · $default", selected = current.isBlank()) { choose("") }
        levels.distinct().forEach {
            SelectableRow(
                id = "subagents.level.$it",
                title = if (it == "auto") "自动（服务端默认）" else thinkingLevelLabel(it),
                selected = current == it,
            ) { choose(it) }
        }
    }
}
