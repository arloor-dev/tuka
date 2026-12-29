package com.arloor.tuka.feature.modelsettings

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.foundation.clickable
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import com.arloor.tuka.core.agent.*
import com.arloor.tuka.ui.*
import java.util.Locale
import kotlinx.serialization.json.*

@Composable
internal fun ModelSettingsScreen(
    vm: ModelSettingsViewModel, state: ModelSettingsState, back: () -> Unit, navigate: (String) -> Unit,
    switchTarget: () -> Unit,
) {
    var sheet by remember { mutableStateOf("") }
    val settings = state.settings
    val connections = state.connections
    val runtime = state.runtime
    val default = runtime.defaultModel
    val chat = runtime.chatModelFor(default)
    val catalog = state.catalogs[default] ?: CatalogState()
    SettingsPage("hub", "模型与密钥", vm, state, back, actions = {
        IconButton(vm::refresh, Modifier.tag("refresh"), enabled = !state.loading && !state.saving) {
            Icon(Icons.Default.Refresh, "刷新")
        }
    }) {
        if (state.loading) return@SettingsPage
        if (state.error != null && settings == null && runtime.models.isEmpty()) {
            NoticeBanner(state.error, BannerTone.Error, Modifier.tag("offline"))
            Row {
                Action("retry", "重试", click = vm::refresh)
                Action("switchTarget", "切换目标", click = switchTarget)
            }
            return@SettingsPage
        }
        if (!state.editable || settings == null) {
            NoticeBanner("当前连接仅支持切换默认模型、具体模型与思考强度。", BannerTone.Info, Modifier.tag("limited"))
            Panel("limitedCard") {
                Item("defaultCard", "默认模型", runtime.label(default), enabled = runtime.models.isNotEmpty()) { sheet = "default" }
                if (chat != null) {
                    if (default != "deepseek") Item("limited.model", "具体模型", chat.id) {
                        vm.catalog(default)
                        sheet = "model"
                    }
                    Item("limited.thinking", "思考强度", agentThinkingLevelLabel(chat.thinkingLevel)) { sheet = "thinking" }
                }
            }
            Action("switchTarget", "切换目标", click = switchTarget)
            return@SettingsPage
        }
        if (settings.environmentOverrides.isNotEmpty()) {
            Panel("environment", onClick = { sheet = "env" }) {
                Hint("目标实例有 ${settings.environmentOverrides.size} 项配置受环境变量覆盖（点击查看）", Primary)
            }
        }
        val current = connections.find { it.id == default }
        Panel("defaultCard", onClick = { sheet = "default" }) {
            Heading("默认对话模型")
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(SpacingSm)) {
                if (current != null) Logo(current.id)
                Heading(current?.name ?: "未配置模型", Modifier.weight(1f))
                Hint("切换 ›", Primary)
            }
            if (current?.configured == true) {
                val context = catalog.data?.option(current.model)?.tokenLimits?.let(::formatContextLabel)
                Hint(listOfNotNull("${current.name}（${current.mode}）", current.model,
                    thinkingLevelLabel(current.level), context?.let { "上下文 $it" }).joinToString(" · "))
            } else Hint("尚未配置模型凭据，点击配置", Warning)
            Hint("用于新建对话、飞书对话与定时任务", TextSubtle)
        }
        Heading("内置服务商")
        Panel("providers") {
            connections.take(builtinIds.size).forEachIndexed { i, c ->
                if (i > 0) HorizontalDivider(color = Border)
                val oauth = settings.openAiOAuth.takeIf { c.source == "openaiOAuth" }
                val count = oauth?.accounts?.size?.takeIf { it > 0 }?.let { "（$it 账号）" }.orEmpty()
                val status = when {
                    oauth?.needsReauth == true -> "需重登"
                    oauth?.connected == true && !oauth.planUsageGranted -> "缺少额度权限"
                    c.configured -> "已配置"
                    else -> "未配置"
                }
                val subtitle = when {
                    !c.configured && oauth != null -> "尚未登录 ChatGPT 账号"
                    !c.configured -> "尚未配置凭据"
                    else -> "${c.mode}$count · ${c.model} · ${thinkingLevelLabel(c.level)}"
                }
                Item("provider.${c.id}", c.name, subtitle,
                    c.id, !state.saving, badge = status, singleLineSubtitle = true,
                    color = when (status) { "已配置" -> Success; "未配置" -> TextMuted; else -> Warning }) {
                    navigate("provider/${c.id}")
                }
                if (c.id == "opencode-go") state.openCode.data?.let {
                    val peak = maxOf(it.rolling, it.weekly, it.monthly)
                    val tone = when { peak >= 90 -> Danger; peak >= 70 -> Warning; else -> Primary }
                    Hint("5 小时 ${it.rolling}% · 本周 ${it.weekly}% · 本月 ${it.monthly}%", tone)
                    if (state.openCode.error != null) Badge("刷新失败 · 显示上次数据", Warning)
                }
                if (oauth != null) state.codex.data?.takeIf { it.available && it.windows.isNotEmpty() &&
                    matchCodexUsageAccount(it, oauth.accounts) != null }?.let { usage ->
                    val peak = usage.windows.maxOf { it.usedPercent }
                    val tone = when { peak >= 90 -> Danger; peak >= 70 -> Warning; else -> Primary }
                    Hint(usage.windows.joinToString(" · ") { "${formatCodexWindowTitle(it.limitWindowSeconds, it.id)} ${it.usedPercent}%" }, tone)
                    if (state.codex.error != null) Badge("刷新失败 · 显示上次数据", Warning)
                }
            }
        }
        val third = settings.thirdPartyResponses
        if (third.isNotEmpty() || settings.webSearch.sources.isNotEmpty()) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Heading("三方 Responses API", Modifier.weight(1f))
                Badge("已配置 ${third.count { it.hasApiKey }} 个")
                Action("responses.add", "+ 添加", !state.saving) { navigate("responses/new") }
            }
            Panel("responses") {
                if (third.isEmpty()) {
                    Hint("连接兼容 Responses API 的网关或自建服务。")
                    Action("responses.first", "添加第一个连接", !state.saving) { navigate("responses/new") }
                }
                third.forEachIndexed { index, c ->
                    if (index > 0) HorizontalDivider(color = Border)
                    val badges = buildList {
                        if (!c.hasApiKey) add("已停用" to TextMuted)
                        else {
                            if (c.id == default) add("默认" to Primary)
                            if ("web_search" in c.hostedTools) add("服务端搜索" to Success)
                            if (isEmpty()) add("已配置" to Success)
                        }
                    }
                    Row(
                        Modifier.fillMaxWidth().tag("responses.${c.id}")
                            .clickable(enabled = !state.saving) { navigate("responses/${c.id}") }
                            .heightIn(min = 48.dp).padding(vertical = 6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(SpacingSm),
                    ) {
                        Hint("●", if (c.hasApiKey) Success else TextSubtle)
                        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(SpacingXs)) {
                                Heading(c.name)
                                badges.forEach { (label, tone) -> Badge(label, tone) }
                            }
                            Text(
                                "${c.model} · ${c.baseUrl}",
                                style = MaterialTheme.typography.bodySmall,
                                color = TextMuted,
                                maxLines = 1,
                                overflow = androidx.compose.ui.text.style.TextOverflow.Ellipsis,
                            )
                        }
                        Icon(androidx.compose.material.icons.Icons.AutoMirrored.Filled.KeyboardArrowRight, null, tint = TextSubtle)
                    }
                }
            }
        }
        Heading("路由与策略")
        Panel("policies") {
            val specs = settings.subagentModels.specs()
            val count = specs.values.count { it.provider.isNotEmpty() }
            val summary = specs.entries.joinToString(" · ") { (role, spec) ->
                "${roles[role]} ${if (spec.provider.isBlank()) "跟随" else connections.find { it.id == spec.provider }?.name ?: "失效"}"
            }
            Item("subagents", "子代理模型", summary, enabled = !state.saving,
                badge = if (count == 0) "全部跟随" else "已指定 $count/3") { navigate("subagents") }
            specs.forEach { (role, spec) ->
                roleWarning(role, spec, connections.find { it.id == spec.provider }, state.catalogs[spec.provider]?.data)
                    ?.let { Hint("${roles[role]} · $it", Warning) }
            }
            val view = settings.webSearch
            if (view.sources.isNotEmpty()) {
                HorizontalDivider(color = Border)
                val search = computeSearchPanelSummary(view, credentials = state.searchCredentials)
                val activeLabel = search.header.removePrefix("当前生效：")
                Item("webSearch", "联网搜索", view.sources.filter { it.enabled }.joinToString(" → ") { searchName(it.id) },
                    enabled = !state.saving, badge = activeLabel, singleLineSubtitle = true,
                    color = if (SearchRole.ActiveNow in search.rows) Success else TextMuted) {
                    navigate("web_search")
                }
            }
            HorizontalDivider(color = Border)
            val context = settings.context
            Toggle("idle.enabled", "闲时自动压缩上下文", context.idleCompactionEnabled, !state.saving) {
                vm.save(buildJsonObject { putJsonObject("context") { put("idleCompactionEnabled", it) } })
            }
            Item("idle.thresholds", "触发阈值", String.format(Locale.US, "空闲 %d 分钟 · 上下文 ≥ %,d tokens",
                context.idleCompactionMinutes, context.idleCompactionMinTokens), enabled = !state.saving, badge = "调整") { sheet = "idle" }
        }
    }
    val close = { sheet = "" }
    when (sheet) {
        "env" -> AlertDialog(onDismissRequest = close, modifier = Modifier.tagRoot("overrides"),
            title = { Text("环境变量覆盖") }, text = { Text(settings?.environmentOverrides.orEmpty().joinToString("\n"), Modifier.verticalScroll(rememberScrollState())) },
            confirmButton = { Action("overrides.close", "知道了", click = close) })
        "default" -> DefaultModelPickerSheet(state, close, navigate, vm::chooseDefault)
        "idle" -> if (settings != null) IdleCompactionSheet(settings.context, close, vm::saveContext)
        "model" -> ModelCatalogSheet(catalog, chat?.id.orEmpty(), null, close, { vm.catalog(default, true) }) { id ->
            close()
            vm.chooseModel(id, catalog.data?.option(id)?.defaultThinking?.takeIf { it.isNotBlank() }
                ?: if (default.startsWith("responses-")) "auto" else chat?.thinkingLevel ?: "high")
        }
        "thinking" -> if (chat != null) Sheet("limited.thinkingSheet", "思考强度", close) {
            val option = catalog.data?.option(chat.id)
            val levels = option?.thinkingLevels?.takeIf { it.isNotEmpty() } ?: chat.thinkingLevels
            (if (default == "deepseek") listOf("low", "high") else levels + "auto").distinct().forEach {
                Item("limited.level.$it", agentThinkingLevelLabel(it, option), selected = it == chat.thinkingLevel, chevron = false) {
                    close()
                    vm.chooseModel(chat.id, it)
                }
            }
        }
    }
}

private fun AgentSettings.label(id: String) =
    modelInfos.find { it.name == id }?.displayName?.takeIf { it.isNotBlank() } ?: agentModelLabel(id)

@Composable
private fun DefaultModelPickerSheet(state: ModelSettingsState, close: () -> Unit, navigate: (String) -> Unit, choose: (String) -> Unit) {
    Sheet("defaultSheet", "默认对话模型", close) {
        val runtime = state.runtime
        val connections = if (state.editable) state.connections else emptyList()
        val ids = if (state.editable) connections.map { it.id } else runtime.models
        ids.groupBy { it.startsWith("responses-") }.forEach { (third, group) ->
            Hint(if (third) "三方 Responses API" else "内置服务商", Primary)
            group.forEach { id ->
                val c = connections.find { it.id == id }
                val ready = if (state.editable) c?.configured == true else true
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Box(Modifier.weight(1f)) {
                        Item("default.$id", c?.name ?: runtime.label(id), c?.model.orEmpty(), id, ready && !state.saving,
                            id == runtime.defaultModel, chevron = false, singleLineSubtitle = true) {
                            close()
                            if (id != runtime.defaultModel) choose(id)
                        }
                    }
                    if (!ready) Action("configure.$id", "去配置 →", !state.saving) {
                        close()
                        navigate(if (third) "responses/$id" else "provider/$id")
                    }
                }
            }
        }
    }
}

private fun ModelSettingsViewModel.saveContext(minutes: Int, tokens: Int) {
    save(buildJsonObject {
        putJsonObject("context") {
            put("idleCompactionMinutes", minutes)
            put("idleCompactionMinTokens", tokens)
        }
    })
}

@Composable
private fun IdleCompactionSheet(context: ContextSettings, close: () -> Unit, apply: (Int, Int) -> Unit) {
    var minutes by remember { mutableStateOf(context.idleCompactionMinutes.toString()) }
    var tokens by remember { mutableStateOf(context.idleCompactionMinTokens.toString()) }
    val time = minutes.toIntOrNull()?.takeIf { it in 1..1440 }
    val minimum = tokens.toIntOrNull()?.takeIf { it in 5000..500000 }
    Sheet("idle.sheet", "闲时自动压缩上下文", close) {
        Field("idle.minutes", "空闲时长（分钟）", minutes, number = true,
            error = if (time == null) "请输入 1–1440 分钟" else null) { minutes = it }
        Field("idle.tokens", "最小上下文阈值（Token）", tokens, number = true,
            error = if (minimum == null) "请输入 5,000–500,000" else null) { tokens = it }
        Hint("运行中、等待回复或已归档的会话不会被打扰。")
        Button({ if (time != null && minimum != null) { close(); apply(time, minimum) } },
            Modifier.fillMaxWidth().tag("idle.apply"), enabled = time != null && minimum != null) { Text("立即应用") }
    }
}
