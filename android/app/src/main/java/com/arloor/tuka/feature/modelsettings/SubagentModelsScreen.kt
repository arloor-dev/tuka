package com.arloor.tuka.feature.modelsettings

import androidx.compose.material3.HorizontalDivider
import androidx.compose.runtime.*
import com.arloor.tuka.core.agent.*
import com.arloor.tuka.ui.*

@Composable
internal fun SubagentModelsScreen(vm: ModelSettingsViewModel, state: ModelSettingsState, back: () -> Unit) {
    val saved = state.settings?.subagentModels?.specs() ?: return
    var specs by remember(saved) { mutableStateOf(saved) }
    val connections = state.connections
    SettingsPage("subagents.editor", "子代理模型", vm, state, back, specs != saved,
        undo = { specs = saved }, save = { vm.save(subagentPatch(saved, specs)) }) {
        Hint("为编码、浏览器与桌面操控子代理单独指定模型。未指定时沿用当前对话模型，连接不可用时自动回退。")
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
                Panel("subagents.$role", warning = warning != null) {
                    Heading("$label · ${role}_agent")
                    val providerLabel = selected?.name ?: when {
                        spec.provider.isBlank() -> "跟随当前对话"
                        spec.provider.startsWith("responses-") -> "已删除连接"
                        else -> agentModelLabel(spec.provider)
                    }
                    Item("$role.provider", "连接服务商", providerLabel) {
                        sheet = "provider"
                    }
                    if (warning != null) {
                        Hint(warning, Warning)
                        if (selected?.configured != true) Action("$role.reset", "重置为跟随") { update(SubagentModelSpec()) }
                    }
                    if (selected?.configured == true) {
                        if (selected.id != "deepseek") {
                            HorizontalDivider(color = Border)
                            Item("$role.model", "具体模型", spec.model.ifBlank { "跟随连接默认（${selected.model}）" }) {
                                vm.catalog(selected.id)
                                sheet = "model"
                            }
                        }
                        val default = if (role == "coding") thinkingLevelLabel(selected.level) else "低/自动"
                        HorizontalDivider(color = Border)
                        Item("$role.thinking", "思考强度", if (spec.thinkingLevel.isBlank()) "默认 · $default"
                            else agentThinkingLevelLabel(spec.thinkingLevel)) { sheet = "thinking" }
                        if (sheet == "model") ModelCatalogSheet(catalog, spec.model, "跟随该连接默认（${selected.model}）",
                            close, { vm.catalog(selected.id, true) }, threshold = 20) {
                            update(if (spec.model == it) spec else spec.copy(model = it, thinkingLevel = ""))
                        }
                        if (sheet == "thinking") {
                            val option = catalog.data?.option(spec.model.ifBlank { selected.model })
                            val levels = resolveLevelsForSpec(selected, option)
                            SubagentThinkingSheet(default, if (selected.id == "deepseek") levels - "auto" else levels + "auto",
                                spec.thinkingLevel, close) { update(spec.copy(thinkingLevel = it)) }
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
        Item("subagents.follow", "跟随当前对话", selected = current.isBlank(), chevron = false) { choose("") }
        connections.forEach {
            Item("subagents.provider.${it.id}", it.name, if (it.configured) it.model else "未配置", it.id,
                it.configured, it.id == current, chevron = false, singleLineSubtitle = true) { choose(it.id) }
        }
    }
}

@Composable
private fun SubagentThinkingSheet(default: String, levels: List<String>, current: String, close: () -> Unit, choose: (String) -> Unit) {
    Sheet("subagents.thinkingSheet", "思考强度", close) {
        Item("subagents.level.default", "默认 · $default", selected = current.isBlank(), chevron = false) { choose("") }
        levels.distinct().forEach {
            Item("subagents.level.$it", if (it == "auto") "自动（服务端默认）" else thinkingLevelLabel(it),
                selected = current == it, chevron = false) { choose(it) }
        }
    }
}
