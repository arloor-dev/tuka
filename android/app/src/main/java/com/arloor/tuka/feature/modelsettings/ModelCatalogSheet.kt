package com.arloor.tuka.feature.modelsettings

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Search
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import com.arloor.tuka.core.agent.*
import com.arloor.tuka.ui.*
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.launch

@Composable
internal fun ModelCatalogSheet(
    catalog: CatalogState, selected: String, default: String?, close: () -> Unit, refresh: () -> Unit,
    threshold: Int = 10, pick: (String) -> Unit,
) {
    var query by remember { mutableStateOf("") }
    val models = catalog.data?.models.orEmpty()
    val filtered = if (models.size <= threshold) models else models.filter {
        it.id.contains(query.trim(), true) || it.name.contains(query.trim(), true)
    }
    Sheet(
        id = "catalog",
        title = "选择模型（${models.size}）",
        close = close,
        subtitle = if (query.isNotBlank()) "匹配 ${filtered.size} / ${models.size} 个模型" else "",
        full = true,
    ) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(SpacingSm)) {
            Box(Modifier.weight(1f)) {
                if (models.size > threshold) {
                    Field("catalog.search", "搜索模型 ID 或名称", query, leadingIcon = Icons.Default.Search, clearable = true) {
                        query = it
                    }
                } else {
                    Hint(if (catalog.loading) "正在加载模型目录…" else "点击列表选择具体模型")
                }
            }
            IconButton(refresh, Modifier.tag("catalog.refresh"), enabled = !catalog.loading) {
                Icon(Icons.Default.Refresh, "刷新目录", tint = TextPrimary)
            }
        }
        if (catalog.error != null) CalloutStrip(catalog.error, Danger)
        if (catalog.loading) LinearProgressIndicator(Modifier.fillMaxWidth())
        LazyColumn(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            if (default != null && query.isBlank()) item {
                SelectableRow("catalog.default", default, subtitle = "留空以跟随默认", selected = selected.isBlank()) { pick("") }
            }
            if (!catalog.loading && filtered.isEmpty()) item {
                Hint("没有匹配的模型", TextSubtle, Modifier.padding(SpacingMd))
            }
            items(filtered, key = { it.id }) { model ->
                val title = model.displayTitle()
                val subtitle = listOfNotNull(
                    model.id.takeIf { it != title },
                    formatContextLabel(model.tokenLimits)?.let { "上下文 $it" },
                    model.defaultThinking.takeIf { it.isNotBlank() }?.let { "推荐 ${thinkingLevelLabel(it)}" },
                ).joinToString(" · ")
                SelectableRow(
                    id = "catalog.${model.id}",
                    title = title,
                    subtitle = subtitle,
                    selected = catalog.data?.option(selected) == model,
                ) { pick(model.id) }
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun ThinkingChips(
    levels: List<String>,
    selected: String,
    option: AgentModelOption?,
    inferred: Boolean = false,
    change: (String) -> Unit,
) {
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Text(
            if (option?.inferred == true || inferred) "思考等级（推断）" else "思考等级",
            style = MaterialTheme.typography.labelLarge,
            color = TextMuted,
        )
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            levels.distinct().forEach { level ->
                val isSelected = selected == level
                FilterChip(
                    selected = isSelected,
                    onClick = { change(level) },
                    label = { Text(if (level == "auto") "模型默认 (auto)" else thinkingLevelLabel(level)) },
                    modifier = Modifier.tag("thinking.$level"),
                    colors = FilterChipDefaults.filterChipColors(
                        selectedContainerColor = PrimaryContainer,
                        selectedLabelColor = Primary,
                    ),
                )
            }
        }
        if (selected.isNotBlank() && selected !in levels) {
            Hint("当前「${thinkingLevelLabel(selected)}」未列出", Warning)
        }
        if (selected == "auto") {
            Hint(
                option?.advertisedDefaultThinking?.takeIf { it.isNotBlank() }
                    ?.let { "选择「模型默认」时使用服务端默认：${thinkingLevelLabel(it)}" } ?: "由服务端决定思考等级",
                TextSubtle,
            )
        }
    }
}

@Composable
internal fun ModelFields(
    vm: ModelSettingsViewModel, state: ModelSettingsState, id: String, request: ProviderCatalogRequest,
    preview: Boolean, problem: String?, model: String, level: String,
    recommended: String? = null, saved: ProviderView? = null,
    onLimitsChange: ((String) -> Unit)? = null,
    change: (String, String) -> Unit,
) {
    var open by remember { mutableStateOf(false) }
    val draftCatalog = remember(request, preview, problem) { mutableStateOf(CatalogState()) }
    val scope = key(request, preview, problem) { rememberCoroutineScope() }
    val catalog = if (preview) draftCatalog.value else state.catalogs[id] ?: CatalogState()
    val effective = model.trim().ifEmpty { recommended.orEmpty() }
    val option = catalog.data?.option(effective)
    val limitsText = if (catalog.data == null) "拉取模型后显示 Token 上限" else formatModelTokenLimits(option?.tokenLimits ?: TokenLimits())
    LaunchedEffect(limitsText) { onLimitsChange?.invoke(limitsText) }

    fun refresh() {
        if (catalog.loading || problem != null) return
        if (!preview) {
            vm.catalog(id, true)
            return
        }
        draftCatalog.value = catalog.copy(loading = true, error = null)
        scope.launch {
            try {
                draftCatalog.value = CatalogState(vm.preview(request, state.generation))
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                draftCatalog.value = catalog.copy(error = e.message ?: "预览失败")
            }
        }
    }
    fun choose(value: String) {
        val next = value.trim()
        val thinking = when {
            next == model.trim() -> level
            recommended == null -> "auto"
            next == saved?.model -> saved.thinkingLevel
            else -> catalog.data?.option(next.ifEmpty { recommended })?.defaultThinking.orEmpty()
        }
        change(value, thinking)
    }

    Field("model", "模型 ID", model, recommended ?: "拉取选择或手动填写模型 ID", clearable = true, change = ::choose)
    Row(horizontalArrangement = Arrangement.spacedBy(SpacingSm), verticalAlignment = Alignment.CenterVertically) {
        TonalButton(
            id = "catalog.fetch",
            title = if (catalog.loading) "拉取中…" else if (catalog.data == null) "拉取模型" else "刷新列表",
            icon = if (catalog.loading) null else Icons.Default.Refresh,
            enabled = !catalog.loading && problem == null,
            click = ::refresh,
        )
        if (catalog.loading) LoadingSpinner(Modifier.size(18.dp), strokeWidth = 2.dp)
        if (catalog.data != null) {
            OutlineChipButton(
                id = "catalog.open",
                title = "选择模型（${catalog.data.models.size}）",
                trailingIcon = Icons.Default.KeyboardArrowDown,
                click = { open = true },
            )
        }
    }
    if (problem != null) CalloutStrip(problem, Warning)
    if (catalog.error != null) CalloutStrip(catalog.error, Danger)
    if (preview && catalog.data != null) Badge("基于未保存连接预览", Primary)
    val levels = when {
        !option?.thinkingLevels.isNullOrEmpty() -> option.thinkingLevels
        saved == null -> emptyList()
        saved.model == model && saved.thinkingLevels.isNotEmpty() -> saved.thinkingLevels
        else -> inferThinkingLevels(request.provider, effective)
    }
    val inferred = option == null && saved != null && (saved.model != model || saved.thinkingLevels.isEmpty())
    val selected = level.ifEmpty { option?.defaultThinking?.takeIf { it.isNotBlank() } ?: "high" }
    ThinkingChips(levels + "auto", selected, option, inferred) { change(model, it) }
    LaunchedEffect(option, model) {
        if (saved != null && saved.model != model.trim() && level.isBlank() && !option?.defaultThinking.isNullOrBlank()) {
            change(model, option.defaultThinking)
        }
    }
    if (recommended == null && onLimitsChange == null) {
        Hint(limitsText, TextSubtle)
    }
    if (open) ModelCatalogSheet(catalog, model, recommended?.let { "使用推荐默认（$it）" }, { open = false }, ::refresh) {
        choose(it)
        open = false
    }
}
