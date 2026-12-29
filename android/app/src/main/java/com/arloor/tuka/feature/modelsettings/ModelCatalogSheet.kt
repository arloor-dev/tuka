package com.arloor.tuka.feature.modelsettings

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Refresh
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
    Sheet("catalog", "选择模型（${models.size}）", close, full = true) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Box(Modifier.weight(1f)) {
                if (models.size > threshold) Field("catalog.search", "搜索 ID 或名称", query) { query = it }
                else Hint(if (catalog.loading) "正在加载目录…" else "模型目录")
            }
            IconButton(refresh, Modifier.tag("catalog.refresh"), enabled = !catalog.loading) {
                Icon(Icons.Default.Refresh, "刷新目录")
            }
        }
        if (catalog.error != null) Hint(catalog.error, Danger)
        if (catalog.loading) LinearProgressIndicator(Modifier.fillMaxWidth())
        val filtered = if (models.size <= threshold) models else models.filter {
            it.id.contains(query.trim(), true) || it.name.contains(query.trim(), true)
        }
        LazyColumn(Modifier.weight(1f)) {
            if (default != null) item {
                Item("catalog.default", default, selected = selected.isBlank(), chevron = false) { pick("") }
            }
            if (!catalog.loading && filtered.isEmpty()) item { Hint("没有匹配的模型") }
            items(filtered) { model ->
                val title = model.displayTitle()
                val subtitle = listOfNotNull(
                    model.id.takeIf { it != title },
                    formatContextLabel(model.tokenLimits)?.let { "上下文窗口 $it" },
                    model.defaultThinking.takeIf { it.isNotBlank() }?.let { "推荐思考 ${thinkingLevelLabel(it)}" },
                ).joinToString(" · ")
                Item("catalog.${model.id}", title, subtitle, selected = catalog.data?.option(selected) == model, chevron = false, singleLineSubtitle = true) { pick(model.id) }
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun ThinkingChips(levels: List<String>, selected: String, option: AgentModelOption?, inferred: Boolean = false, change: (String) -> Unit) {
    Heading(if (option?.inferred == true || inferred) "思考等级（推断）" else "思考等级")
    FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        levels.distinct().forEach { level ->
            FilterChip(selected == level, { change(level) }, { Text(if (level == "auto") "模型默认 (auto)" else thinkingLevelLabel(level)) }, Modifier.tag("thinking.$level"))
        }
    }
    if (selected.isNotBlank() && selected !in levels) Hint("当前「${thinkingLevelLabel(selected)}」未列出", Warning)
    if (selected == "auto") Hint(option?.advertisedDefaultThinking?.takeIf { it.isNotBlank() }
        ?.let { "服务端默认 · ${thinkingLevelLabel(it)}" } ?: "由服务端决定思考等级")
}

@Composable
internal fun ModelFields(
    vm: ModelSettingsViewModel, state: ModelSettingsState, id: String, request: ProviderCatalogRequest,
    preview: Boolean, problem: String?, model: String, level: String,
    recommended: String? = null, saved: ProviderView? = null,
    change: (String, String) -> Unit,
) {
    var open by remember { mutableStateOf(false) }
    // Changing any destination or credential invalidates both the result and the pending request.
    val draftCatalog = remember(request, preview, problem) { mutableStateOf(CatalogState()) }
    val scope = key(request, preview, problem) { rememberCoroutineScope() }
    val catalog = if (preview) draftCatalog.value else state.catalogs[id] ?: CatalogState()
    val effective = model.trim().ifEmpty { recommended.orEmpty() }
    val option = catalog.data?.option(effective)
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
    Field("model", "模型 ID", model, recommended ?: "拉取选择或手动填写模型 ID", change = ::choose)
    Row(horizontalArrangement = Arrangement.spacedBy(SpacingSm), verticalAlignment = Alignment.CenterVertically) {
        Action("catalog.fetch", if (catalog.data == null) "拉取模型" else "刷新列表",
            !catalog.loading && problem == null, click = ::refresh)
        if (catalog.loading) LoadingSpinner(Modifier.size(18.dp))
        if (catalog.data != null) Action("catalog.open", "选择模型（${catalog.data.models.size}）") { open = true }
    }
    if (problem != null) Hint(problem, Warning)
    if (catalog.error != null) Hint(catalog.error, Danger)
    if (preview && catalog.data != null) Badge("草稿目录预览", Primary)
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
    if (recommended == null) {
        Hint(if (catalog.data == null) "拉取模型后显示 Token 上限" else formatModelTokenLimits(option?.tokenLimits ?: TokenLimits()))
    }
    if (open) ModelCatalogSheet(catalog, model, recommended?.let { "使用推荐默认（$it）" }, { open = false }, ::refresh) {
        choose(it)
        open = false
    }
}
