package com.arloor.tuka.feature.modelsettings

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.outlined.Tune
import androidx.compose.material.icons.outlined.WarningAmber
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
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
            Icon(Icons.Default.Refresh, "刷新", tint = TextPrimary)
        }
    }) {
        if (state.loading) return@SettingsPage
        if (state.error != null && settings == null && runtime.models.isEmpty()) {
            NoticeBanner(state.error, BannerTone.Error, Modifier.tag("offline"))
            Row(horizontalArrangement = Arrangement.spacedBy(SpacingSm)) {
                TonalButton("retry", "重试", Icons.Default.Refresh, click = vm::refresh)
                OutlineChipButton("switchTarget", "切换目标", click = switchTarget)
            }
            return@SettingsPage
        }
        if (!state.editable || settings == null) {
            NoticeBanner("当前连接仅支持切换默认模型、具体模型与思考强度。", BannerTone.Info, Modifier.tag("limited"))
            GroupedCard("limitedCard") {
                GroupRow("defaultCard", "默认模型", trailingValue = runtime.label(default), enabled = runtime.models.isNotEmpty()) {
                    sheet = "default"
                }
                if (chat != null) {
                    if (default != "deepseek") {
                        GroupDivider()
                        GroupRow("limited.model", "具体模型", trailingValue = chat.id) {
                            vm.catalog(default)
                            sheet = "model"
                        }
                    }
                    GroupDivider()
                    GroupRow("limited.thinking", "思考强度", trailingValue = agentThinkingLevelLabel(chat.thinkingLevel)) {
                        sheet = "thinking"
                    }
                }
            }
            OutlineChipButton("switchTarget", "切换连接目标", click = switchTarget)
            return@SettingsPage
        }

        // 1. 环境变量覆盖提示条
        if (settings.environmentOverrides.isNotEmpty()) {
            val shape = RoundedCornerShape(12.dp)
            Row(
                modifier = Modifier.fillMaxWidth().clip(shape)
                    .background(PrimaryContainer.copy(alpha = 0.45f))
                    .border(0.75.dp, Primary.copy(alpha = 0.25f), shape)
                    .tag("environment")
                    .clickable { sheet = "env" }
                    .padding(horizontal = SpacingMd, vertical = 11.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(SpacingSm),
            ) {
                Icon(Icons.Outlined.Tune, null, tint = Primary, modifier = Modifier.size(18.dp))
                Text(
                    "目标实例有 ${settings.environmentOverrides.size} 项配置受环境变量覆盖",
                    style = MaterialTheme.typography.bodySmall,
                    color = Primary,
                    fontWeight = FontWeight.Medium,
                    modifier = Modifier.weight(1f),
                )
                Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null, tint = Primary, modifier = Modifier.size(18.dp))
            }
        }

        // 2. 默认对话模型 Hero 卡片
        Column(verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
            SectionLabel("默认对话模型")
            val current = connections.find { it.id == default }
            val heroShape = RoundedCornerShape(CardCornerRadius)
            Column(
                modifier = Modifier.fillMaxWidth().clip(heroShape)
                    .background(Card)
                    .border(1.dp, if (current?.configured == true) Primary.copy(alpha = 0.30f) else WarningBorder, heroShape)
                    .tag("defaultCard")
                    .clickable(enabled = !state.saving) { sheet = "default" }
                    .padding(SpacingLg),
                verticalArrangement = Arrangement.spacedBy(SpacingSm),
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(SpacingMd),
                ) {
                    if (current != null) BrandBadge(current.id, size = 44.dp, iconSize = 24.dp)
                    Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(SpacingSm),
                        ) {
                            Text(
                                text = current?.name ?: "未配置模型",
                                style = MaterialTheme.typography.titleMedium,
                                fontWeight = FontWeight.SemiBold,
                                color = TextPrimary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            if (current?.configured == true) {
                                Badge(current.mode, Primary)
                            }
                        }
                        if (current?.configured == true) {
                            val context = catalog.data?.option(current.model)?.tokenLimits?.let(::formatContextLabel)
                            Text(
                                text = listOfNotNull(
                                    current.model,
                                    "思考 ${thinkingLevelLabel(current.level)}",
                                    context,
                                ).joinToString(" · "),
                                style = MaterialTheme.typography.bodySmall,
                                color = TextMuted,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        } else {
                            Text("尚未配置模型凭据，点击选择或配置", style = MaterialTheme.typography.bodySmall, color = Warning)
                        }
                    }
                    Badge("切换", Primary)
                }
            }
            Hint("用于新建对话、飞书对话与定时任务。", TextSubtle, Modifier.padding(horizontal = SpacingXs))
        }

        // 3. 内置服务商分组
        Column(verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
            SectionLabel("内置服务商")
            GroupedCard("providers") {
                connections.take(builtinIds.size).forEachIndexed { i, c ->
                    if (i > 0) GroupDivider(startPadding = 64.dp)
                    val oauth = settings.openAiOAuth.takeIf { c.source == "openaiOAuth" }
                    val status = when {
                        oauth?.needsReauth == true -> "需重登"
                        oauth?.connected == true && !oauth.planUsageGranted -> "缺少权限"
                        c.configured -> "已配置"
                        else -> "未配置"
                    }
                    val statusColor = when (status) {
                        "已配置" -> Success
                        "未配置" -> TextMuted
                        else -> Warning
                    }
                    val shortMode = when (c.source) {
                        "openaiOAuth" -> oauth?.accounts?.size?.takeIf { it > 0 }?.let { "OAuth($it)" } ?: "OAuth"
                        "googleAiStudio" -> "AI Studio"
                        "gemini" -> "Vertex AI"
                        else -> "API Key"
                    }
                    val subtitle = when {
                        !c.configured && oauth != null -> "尚未登录 ChatGPT 账号"
                        !c.configured -> "尚未配置凭据"
                        else -> "$shortMode · ${c.model} · ${thinkingLevelLabel(c.level)}"
                    }
                    val openCodeUsage = if (c.id == "opencode-go") state.openCode.data else null
                    val codexUsage = if (oauth != null) {
                        state.codex.data?.takeIf {
                            it.available && it.windows.isNotEmpty() && matchCodexUsageAccount(it, oauth.accounts) != null
                        }
                    } else null
                    val usagePills: (@Composable ColumnScope.() -> Unit)? = when {
                        codexUsage != null -> ({
                            @OptIn(ExperimentalLayoutApi::class)
                            FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                                codexUsage.windows.sortedBy { it.limitWindowSeconds.takeIf { n -> n > 0 } ?: Long.MAX_VALUE }
                                    .forEach { w ->
                                        MiniUsagePill(formatCodexWindowTitle(w.limitWindowSeconds, w.id), w.usedPercent)
                                    }
                                if (state.codex.error != null) Badge("刷新失败", Warning)
                            }
                        })
                        openCodeUsage != null -> ({
                            @OptIn(ExperimentalLayoutApi::class)
                            FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                                MiniUsagePill("5 小时", openCodeUsage.rolling)
                                MiniUsagePill("本周", openCodeUsage.weekly)
                                MiniUsagePill("本月", openCodeUsage.monthly)
                                if (state.openCode.error != null) Badge("刷新失败", Warning)
                            }
                        })
                        else -> null
                    }
                    GroupRow(
                        id = "provider.${c.id}",
                        title = c.name,
                        subtitle = subtitle,
                        logo = c.id,
                        enabled = !state.saving,
                        badge = status,
                        badgeColor = statusColor,
                        badgeDot = status == "已配置",
                        bottomContent = usagePills,
                    ) { navigate("provider/${c.id}") }
                }
            }
        }

        // 4. 三方 Responses API
        val third = settings.thirdPartyResponses
        if (third.isNotEmpty() || settings.webSearch.sources.isNotEmpty()) {
            Column(verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(SpacingSm),
                ) {
                    SectionLabel("三方 Responses API", Modifier.weight(1f))
                    val activeCount = third.count { it.hasApiKey }
                    if (activeCount > 0) Badge("已配置 $activeCount 个", Success)
                    TonalButton("responses.add", "添加", Icons.Default.Add, enabled = !state.saving) {
                        navigate("responses/new")
                    }
                }
                GroupedCard("responses") {
                    if (third.isEmpty()) {
                        Column(
                            Modifier.fillMaxWidth().padding(SpacingLg),
                            verticalArrangement = Arrangement.spacedBy(SpacingSm),
                        ) {
                            Hint("尚未添加三方 Responses API，可接入自定义兼容 OpenAI Responses 协议的模型网关。")
                            OutlineChipButton("responses.first", "添加第一个连接", Icons.Default.Add, enabled = !state.saving) {
                                navigate("responses/new")
                            }
                        }
                    } else {
                        third.forEachIndexed { index, c ->
                            if (index > 0) GroupDivider()
                            val badges = buildList {
                                if (!c.hasApiKey) add("已停用" to TextMuted)
                                else {
                                    if (c.id == default) add("默认" to Primary)
                                    if ("web_search" in c.hostedTools) add("服务端搜索" to Success)
                                    if (isEmpty()) add("已配置" to Success)
                                }
                            }
                            Row(
                                modifier = Modifier.fillMaxWidth().tag("responses.${c.id}")
                                    .clickable(enabled = !state.saving) { navigate("responses/${c.id}") }
                                    .padding(horizontal = SpacingLg, vertical = 13.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(SpacingMd),
                            ) {
                                StatusDot(if (c.hasApiKey) Success else TextSubtle, size = 8.dp)
                                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                                    Row(
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                                    ) {
                                        Text(
                                            c.name,
                                            style = MaterialTheme.typography.bodyLarge,
                                            fontWeight = FontWeight.Medium,
                                            color = if (c.hasApiKey) TextPrimary else TextMuted,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                        badges.forEach { (label, tone) -> Badge(label, tone) }
                                    }
                                    Text(
                                        "${c.model} · ${c.baseUrl}",
                                        style = MaterialTheme.typography.bodySmall,
                                        color = TextMuted,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                                Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null, tint = TextSubtle, modifier = Modifier.size(20.dp))
                            }
                        }
                    }
                }
            }
        }

        // 5. 路由与策略
        Column(verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
            SectionLabel("路由与策略")
            GroupedCard("policies") {
                val specs = settings.subagentModels.specs()
                val count = specs.values.count { it.provider.isNotEmpty() }
                val summary = specs.entries.joinToString(" · ") { (role, spec) ->
                    "${roles[role]} ${if (spec.provider.isBlank()) "跟随" else connections.find { it.id == spec.provider }?.name ?: "失效"}"
                }
                val warnings = specs.mapNotNull { (role, spec) ->
                    roleWarning(role, spec, connections.find { it.id == spec.provider }, state.catalogs[spec.provider]?.data)
                        ?.let { "${roles[role]}：$it" }
                }
                GroupRow(
                    id = "subagents",
                    title = "子代理模型",
                    subtitle = summary,
                    enabled = !state.saving,
                    badge = if (count == 0) "全部跟随" else "已指定 $count/3",
                    badgeColor = if (warnings.isNotEmpty()) Warning else if (count > 0) Primary else TextMuted,
                    bottomContent = if (warnings.isNotEmpty()) ({
                        warnings.forEach { msg ->
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(5.dp),
                            ) {
                                Icon(Icons.Outlined.WarningAmber, null, tint = Warning, modifier = Modifier.size(14.dp))
                                Text(msg, style = MaterialTheme.typography.bodySmall, color = Warning, maxLines = 1, overflow = TextOverflow.Ellipsis)
                            }
                        }
                    }) else null,
                ) { navigate("subagents") }

                val view = settings.webSearch
                if (view.sources.isNotEmpty()) {
                    GroupDivider()
                    val search = computeSearchPanelSummary(view, credentials = state.searchCredentials)
                    val active = SearchRole.ActiveNow in search.rows
                    GroupRow(
                        id = "webSearch",
                        title = "联网搜索",
                        subtitle = view.sources.filter { it.enabled }.joinToString(" → ") { searchName(it.id) },
                        enabled = !state.saving,
                        badge = search.header.removePrefix("当前生效："),
                        badgeColor = if (active) Success else TextMuted,
                        badgeDot = active,
                    ) { navigate("web_search") }
                }

                GroupDivider()
                val context = settings.context
                Toggle(
                    id = "idle.enabled",
                    title = "闲时自动压缩上下文",
                    subtitle = "空闲后后台压缩长上下文，降低后续消耗",
                    checked = context.idleCompactionEnabled,
                    enabled = !state.saving,
                    modifier = Modifier.padding(horizontal = SpacingLg, vertical = 10.dp),
                ) {
                    vm.save(buildJsonObject { putJsonObject("context") { put("idleCompactionEnabled", it) } })
                }
                GroupDivider()
                GroupRow(
                    id = "idle.thresholds",
                    title = "触发阈值",
                    subtitle = String.format(Locale.US, "空闲 %d 分钟 · 上下文 ≥ %,d tokens",
                        context.idleCompactionMinutes, context.idleCompactionMinTokens),
                    enabled = !state.saving,
                    trailingValue = "调整",
                    trailingColor = Primary,
                ) { sheet = "idle" }
            }
        }
    }

    val close = { sheet = "" }
    when (sheet) {
        "env" -> AlertDialog(
            onDismissRequest = close,
            modifier = Modifier.tagRoot("overrides"),
            title = { Text("环境变量覆盖") },
            text = {
                Column(
                    Modifier.verticalScroll(rememberScrollState()),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Hint("以下环境变量由目标 Tuka 宿主机注入，将覆盖配置文件中的对应项：")
                    settings?.environmentOverrides.orEmpty().forEach { name ->
                        Text(
                            name,
                            style = MaterialTheme.typography.bodySmall.copy(fontFamily = androidx.compose.ui.text.font.FontFamily.Monospace),
                            color = TextPrimary,
                        )
                    }
                }
            },
            confirmButton = { Action("overrides.close", "知道了", click = close) },
        )
        "default" -> DefaultModelPickerSheet(state, close, navigate, vm::chooseDefault)
        "idle" -> if (settings != null) IdleCompactionSheet(settings.context, close, vm::saveContext)
        "model" -> ModelCatalogSheet(catalog, chat?.id.orEmpty(), null, close, { vm.catalog(default, true) }) { id ->
            close()
            vm.chooseModel(id, catalog.data?.option(id)?.defaultThinking?.takeIf { it.isNotBlank() }
                ?: if (default.startsWith("responses-")) "auto" else chat?.thinkingLevel ?: "high")
        }
        "thinking" -> if (chat != null) Sheet("limited.thinkingSheet", "思考强度", close, subtitle = "仅对新对话及未覆盖会话生效") {
            val option = catalog.data?.option(chat.id)
            val levels = option?.thinkingLevels?.takeIf { it.isNotEmpty() } ?: chat.thinkingLevels
            (if (default == "deepseek") listOf("low", "high") else levels + "auto").distinct().forEach {
                SelectableRow("limited.level.$it", agentThinkingLevelLabel(it, option), selected = it == chat.thinkingLevel) {
                    close()
                    vm.chooseModel(chat.id, it)
                }
            }
        }
    }
}

@Composable
private fun MiniUsagePill(label: String, percent: Int) {
    val color = when {
        percent >= 90 -> Danger
        percent >= 70 -> Warning
        else -> TextMuted
    }
    val bg = when {
        percent >= 90 -> Danger.copy(alpha = 0.11f)
        percent >= 70 -> Warning.copy(alpha = 0.12f)
        else -> CardVariant
    }
    Row(
        modifier = Modifier.clip(RoundedCornerShape(6.dp)).background(bg)
            .padding(horizontal = 7.dp, vertical = 2.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Text(label, style = MaterialTheme.typography.labelSmall, color = TextSubtle)
        Text("$percent%", style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.SemiBold, color = color)
    }
}

private fun AgentSettings.label(id: String) =
    modelInfos.find { it.name == id }?.displayName?.takeIf { it.isNotBlank() } ?: agentModelLabel(id)

@Composable
private fun DefaultModelPickerSheet(
    state: ModelSettingsState,
    close: () -> Unit,
    navigate: (String) -> Unit,
    choose: (String) -> Unit,
) {
    Sheet("defaultSheet", "默认对话模型", close, subtitle = "用于新建对话、飞书对话与定时任务") {
        val runtime = state.runtime
        val connections = if (state.editable) state.connections else emptyList()
        val ids = if (state.editable) connections.map { it.id } else runtime.models
        val grouped = ids.groupBy { it.startsWith("responses-") }
        grouped.entries.forEachIndexed { groupIdx, (third, group) ->
            if (groupIdx > 0) Spacer(Modifier.height(SpacingSm))
            SectionLabel(if (third) "三方 Responses API" else "内置服务商")
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                group.forEach { id ->
                    val c = connections.find { it.id == id }
                    val ready = if (state.editable) c?.configured == true else true
                    SelectableRow(
                        id = "default.$id",
                        title = c?.name ?: runtime.label(id),
                        subtitle = if (ready) c?.model.orEmpty() else "尚未配置凭据",
                        logo = id,
                        enabled = ready && !state.saving,
                        selected = id == runtime.defaultModel,
                        trailing = if (!ready) ({
                            TonalButton("configure.$id", "去配置", enabled = !state.saving) {
                                close()
                                navigate(if (third) "responses/$id" else "provider/$id")
                            }
                        }) else null,
                    ) {
                        close()
                        if (id != runtime.defaultModel) choose(id)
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
    Sheet("idle.sheet", "闲时自动压缩上下文", close, subtitle = "运行中、等待回复或已归档的会话不会被打扰") {
        Field(
            id = "idle.minutes",
            label = "空闲时长",
            value = minutes,
            hint = "20（范围 1–1440）",
            number = true,
            suffix = "分钟",
            error = if (time == null) "请输入 1–1440 分钟" else null,
        ) { minutes = it }
        Field(
            id = "idle.tokens",
            label = "最小上下文阈值",
            value = tokens,
            hint = "85000（范围 5,000–500,000）",
            number = true,
            suffix = "tokens",
            error = if (minimum == null) "请输入 5,000–500,000" else null,
        ) { tokens = it }
        Spacer(Modifier.height(SpacingXs))
        Button(
            onClick = { if (time != null && minimum != null) { close(); apply(time, minimum) } },
            modifier = Modifier.fillMaxWidth().height(48.dp).tag("idle.apply"),
            enabled = time != null && minimum != null,
            shape = RoundedCornerShape(12.dp),
        ) { Text("立即应用", style = MaterialTheme.typography.titleSmall) }
    }
}
