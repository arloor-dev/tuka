package com.anonymous.stocknative.nativeapp.feature.memories

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.ExperimentalMaterialApi
import androidx.compose.material.pullrefresh.PullRefreshIndicator
import androidx.compose.material.pullrefresh.pullRefresh
import androidx.compose.material.pullrefresh.rememberPullRefreshState
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.BottomSheetDefaults
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle as collectState
import com.anonymous.stocknative.nativeapp.core.agent.AgentMemoryDraft
import com.anonymous.stocknative.nativeapp.core.agent.AgentMemoryNote
import com.anonymous.stocknative.nativeapp.core.agent.agentMemoryCategories
import com.anonymous.stocknative.nativeapp.core.agent.agentMemoryCategoryLabel
import com.anonymous.stocknative.nativeapp.core.util.formatDateTime
import com.anonymous.stocknative.nativeapp.feature.agent.MarkdownText
import com.anonymous.stocknative.nativeapp.feature.agent.rememberMarkdownRenderer
import com.anonymous.stocknative.nativeapp.ui.BannerTone
import com.anonymous.stocknative.nativeapp.ui.Card
import com.anonymous.stocknative.nativeapp.ui.Danger
import com.anonymous.stocknative.nativeapp.ui.LocalStockColors
import com.anonymous.stocknative.nativeapp.ui.NoticeBanner
import com.anonymous.stocknative.nativeapp.ui.PageHorizontalPadding
import com.anonymous.stocknative.nativeapp.ui.PageTopBar
import com.anonymous.stocknative.nativeapp.ui.Primary
import com.anonymous.stocknative.nativeapp.ui.SectionCard
import com.anonymous.stocknative.nativeapp.ui.SpacingLg
import com.anonymous.stocknative.nativeapp.ui.SpacingMd
import com.anonymous.stocknative.nativeapp.ui.SpacingSm
import com.anonymous.stocknative.nativeapp.ui.SpacingXs
import com.anonymous.stocknative.nativeapp.ui.SyncExpandedBottomSheetOnHeightChange
import com.anonymous.stocknative.nativeapp.ui.TextMuted
import com.anonymous.stocknative.nativeapp.ui.TextPrimary

@OptIn(ExperimentalComposeUiApi::class, ExperimentalLayoutApi::class, ExperimentalMaterialApi::class)
@Composable
fun MemoryListScreen(
    viewModel: MemoryListViewModel,
    onBack: () -> Unit,
    onOpenTargetManager: (() -> Unit)? = null,
) {
    val uiState by viewModel.uiState.collectState()
    val visibleNotes = uiState.visibleNotes

    val listState = rememberLazyListState()
    val pullRefreshState = rememberPullRefreshState(
        refreshing = uiState.loading && uiState.loaded,
        onRefresh = { viewModel.load(force = true) },
    )

    LaunchedEffect(Unit) { viewModel.load() }
    LaunchedEffect(uiState.actionError) {
        if (!uiState.actionError.isNullOrBlank()) listState.animateScrollToItem(0)
    }

    Box(
        modifier = Modifier
            .fillMaxSize()
            .semantics { testTagsAsResourceId = true }
            .testTag("memories.screen"),
    ) {
        Column(modifier = Modifier.fillMaxSize()) {
            PageTopBar(
                title = "长期记忆",
                onBack = onBack,
                backTestTag = "memories.back",
                modifier = Modifier.statusBarsPadding(),
                actions = {
                    if (uiState.enabled) {
                        Button(
                            onClick = { viewModel.openCreate() },
                            colors = ButtonDefaults.buttonColors(containerColor = Primary),
                            contentPadding = PaddingValues(horizontal = SpacingMd, vertical = 6.dp),
                            modifier = Modifier.testTag("memories.create"),
                        ) {
                            Text("新建")
                        }
                    }
                },
            )

            Box(
                modifier = Modifier
                    .weight(1f)
                    .fillMaxWidth()
                    .pullRefresh(pullRefreshState),
            ) {
                LazyColumn(
                    state = listState,
                    modifier = Modifier
                        .fillMaxSize()
                        .navigationBarsPadding()
                        .padding(horizontal = PageHorizontalPadding),
                    contentPadding = PaddingValues(top = SpacingMd, bottom = SpacingLg),
                    verticalArrangement = Arrangement.spacedBy(SpacingMd),
                ) {
                    item {
                        Text(
                            "AI 会在对话中记住你的偏好和事实，网页、App 与飞书私聊共享。删除或修改后从下一轮对话开始生效。",
                            style = MaterialTheme.typography.bodySmall,
                            color = TextMuted,
                        )
                    }

            if (!uiState.enabled) {
                item {
                    NoticeBanner(text = "长期记忆功能暂未启用。", tone = BannerTone.Info)
                }
            }

            if (!uiState.error.isNullOrBlank()) {
                item {
                    Column(verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
                        NoticeBanner(text = uiState.error.orEmpty(), tone = BannerTone.Error)
                        Row(horizontalArrangement = Arrangement.spacedBy(SpacingSm)) {
                            OutlinedButton(onClick = { viewModel.load(force = true) }) {
                                Text("重试")
                            }
                            if (onOpenTargetManager != null) {
                                OutlinedButton(
                                    onClick = onOpenTargetManager,
                                    modifier = Modifier.testTag("memories.switchTarget"),
                                ) {
                                    Text("切换目标")
                                }
                            }
                        }
                    }
                }
            }

            if (!uiState.actionError.isNullOrBlank()) {
                item {
                    NoticeBanner(
                        text = uiState.actionError.orEmpty(),
                        tone = BannerTone.Error,
                        modifier = Modifier.testTag("memories.actionError"),
                    )
                }
            }

            if (!uiState.notice.isNullOrBlank()) {
                item {
                    NoticeBanner(
                        text = uiState.notice.orEmpty(),
                        tone = BannerTone.Success,
                        modifier = Modifier.testTag("memories.notice"),
                    )
                }
            }

            if (uiState.loading && uiState.notes.isEmpty()) {
                item { NoticeBanner(text = "正在加载长期记忆…", tone = BannerTone.Info) }
            }

            if (uiState.enabled && uiState.notes.isNotEmpty()) {
                item {
                    Column(verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .horizontalScroll(rememberScrollState()),
                            horizontalArrangement = Arrangement.spacedBy(SpacingXs),
                        ) {
                            FilterChip(
                                selected = uiState.category == null,
                                onClick = { viewModel.setCategory(null) },
                                label = { Text("全部 ${uiState.notes.size}") },
                                modifier = Modifier.testTag("memories.filter.all"),
                            )
                            agentMemoryCategories.forEach { option ->
                                val count = uiState.notes.count { it.category == option.value }
                                FilterChip(
                                    selected = uiState.category == option.value,
                                    onClick = { viewModel.setCategory(option.value) },
                                    label = { Text("${option.label} $count") },
                                    modifier = Modifier.testTag("memories.filter.${option.value}"),
                                )
                            }
                        }
                        OutlinedTextField(
                            value = uiState.query,
                            onValueChange = viewModel::setQuery,
                            placeholder = { Text("搜索名称、摘要或范围") },
                            singleLine = true,
                            modifier = Modifier
                                .fillMaxWidth()
                                .testTag("memories.search"),
                        )
                    }
                }
            }

            if (uiState.enabled && uiState.loaded && uiState.notes.isEmpty() && uiState.error.isNullOrBlank()) {
                item {
                    SectionCard {
                        Column(
                            modifier = Modifier.fillMaxWidth(),
                            verticalArrangement = Arrangement.spacedBy(SpacingSm),
                        ) {
                            Text("还没有长期记忆", style = MaterialTheme.typography.titleSmall)
                            Text(
                                "在对话里说“记住我……”，AI 会自动保存；也可以在这里手动添加。",
                                style = MaterialTheme.typography.bodyMedium,
                                color = TextMuted,
                            )
                            Button(
                                onClick = { viewModel.openCreate() },
                                colors = ButtonDefaults.buttonColors(containerColor = Primary),
                                modifier = Modifier.testTag("memories.emptyCreate"),
                            ) {
                                Text("添加第一条记忆")
                            }
                        }
                    }
                }
            }

            if (uiState.notes.isNotEmpty() && visibleNotes.isEmpty()) {
                item {
                    Text(
                        "没有匹配的记忆",
                        style = MaterialTheme.typography.bodyMedium,
                        color = TextMuted,
                        modifier = Modifier.testTag("memories.noMatch"),
                    )
                }
            }

            items(visibleNotes.size, key = { visibleNotes[it].path }) { index ->
                val note = visibleNotes[index]
                MemoryCard(
                    note = note,
                    busy = uiState.loadingPath == note.path,
                    onView = { viewModel.openView(note) },
                    onEdit = { viewModel.openEdit(note) },
                    onDelete = { viewModel.askDelete(note) },
                )
            }
                }

                PullRefreshIndicator(
                    refreshing = uiState.loading && uiState.loaded,
                    state = pullRefreshState,
                    modifier = Modifier.align(Alignment.TopCenter),
                )
            }
        }

        uiState.viewing?.let { viewing ->
            val viewEpoch = uiState.viewEpoch
            key(viewEpoch) {
                MemoryViewSheet(
                    viewing = viewing,
                    onDismiss = { viewModel.closeView(viewEpoch) },
                    onRetry = { viewModel.openView(viewing.note) },
                    onEdit = { viewModel.openEdit(viewing.note) },
                    onDelete = { viewModel.askDelete(viewing.note) },
                )
            }
        }

        if (uiState.formOpen) {
            key(uiState.formEpoch) {
                val formEpoch = uiState.formEpoch
                MemoryFormSheet(
                    uiState = uiState,
                    onDismiss = { viewModel.closeForm(formEpoch) },
                    onChange = viewModel::updateForm,
                    onSubmit = { viewModel.submit() },
                )
            }
        }
    }

    uiState.deleteTarget?.let { target ->
        AlertDialog(
            onDismissRequest = { viewModel.cancelDelete() },
            modifier = Modifier.semantics { testTagsAsResourceId = true },
            title = { Text("删除记忆") },
            text = { Text("确定删除「${target.name}」？删除后从下一轮对话开始不再使用。") },
            confirmButton = {
                TextButton(
                    onClick = { viewModel.confirmDelete() },
                    enabled = !uiState.deleting,
                    modifier = Modifier.testTag("memories.deleteConfirm"),
                ) {
                    Text(if (uiState.deleting) "删除中…" else "删除", color = Danger)
                }
            },
            dismissButton = {
                TextButton(onClick = { viewModel.cancelDelete() }, enabled = !uiState.deleting) {
                    Text("取消")
                }
            },
        )
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun MemoryCard(
    note: AgentMemoryNote,
    busy: Boolean,
    onView: () -> Unit,
    onEdit: () -> Unit,
    onDelete: () -> Unit,
) {
    SectionCard(
        modifier = Modifier
            .clickable(onClick = onView)
            .testTag("memories.card.${note.path}"),
    ) {
        Column(verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
            Row(
                horizontalArrangement = Arrangement.spacedBy(SpacingXs),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    note.name,
                    style = MaterialTheme.typography.titleSmall.copy(fontWeight = FontWeight.SemiBold),
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f, fill = false),
                )
                CategoryChip(note.category)
            }
            Text(
                note.summary,
                style = MaterialTheme.typography.bodyMedium,
                color = TextPrimary,
                maxLines = 3,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                "范围 ${note.scope} · 更新于 ${formatDateTime(note.updatedAt)}",
                style = MaterialTheme.typography.bodySmall,
                color = TextMuted,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            FlowRow(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(SpacingSm, Alignment.End),
            ) {
                OutlinedButton(
                    onClick = onEdit,
                    enabled = !busy,
                    modifier = Modifier.testTag("memories.edit.${note.path}"),
                ) {
                    Text(if (busy) "读取中…" else "编辑")
                }
                OutlinedButton(onClick = onDelete, modifier = Modifier.testTag("memories.delete.${note.path}")) {
                    Text("删除", color = Danger)
                }
            }
        }
    }
}

@Composable
private fun CategoryChip(category: String) {
    val isDark = LocalStockColors.current.isDark
    val (background, foreground) = if (isDark) {
        when (category) {
            "preference" -> Color(0xFF232B52) to Color(0xFFA5B4FC)
            "feedback" -> Color(0xFF3E2F14) to Color(0xFFFCD34D)
            "fact" -> Color(0xFF15382B) to Color(0xFF6EE7B7)
            "project" -> Color(0xFF2F234A) to Color(0xFFC4B5FD)
            else -> Color(0xFF262B36) to Color(0xFFD1D5DB)
        }
    } else {
        when (category) {
            "preference" -> Color(0xFFEEF2FF) to Color(0xFF4338CA)
            "feedback" -> Color(0xFFFFFBEB) to Color(0xFFB45309)
            "fact" -> Color(0xFFECFDF5) to Color(0xFF047857)
            "project" -> Color(0xFFF5F3FF) to Color(0xFF6D28D9)
            else -> Color(0xFFF3F4F6) to Color(0xFF4B5563)
        }
    }
    Box(
        modifier = Modifier
            .clip(RoundedCornerShape(999.dp))
            .background(background)
            .padding(horizontal = 8.dp, vertical = 2.dp),
    ) {
        Text(agentMemoryCategoryLabel(category), style = MaterialTheme.typography.labelSmall, color = foreground)
    }
}

@Composable
private fun MemoryViewSheet(
    viewing: MemoryViewState,
    onDismiss: () -> Unit,
    onRetry: () -> Unit,
    onEdit: () -> Unit,
    onDelete: () -> Unit,
) {
    val renderer = rememberMarkdownRenderer()
    MemorySheet(tag = "memories.viewSheet", onDismiss = onDismiss) {
        Row(
            horizontalArrangement = Arrangement.spacedBy(SpacingXs),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                viewing.note.name,
                style = MaterialTheme.typography.titleMedium,
                modifier = Modifier.weight(1f, fill = false),
            )
            CategoryChip(viewing.note.category)
        }
        Text(viewing.note.summary, style = MaterialTheme.typography.bodyMedium, color = TextPrimary)
        Text(
            "范围 ${viewing.note.scope} · 更新于 ${formatDateTime(viewing.note.updatedAt)}",
            style = MaterialTheme.typography.bodySmall,
            color = TextMuted,
        )
        val body = viewing.body
        if (viewing.error != null) {
            NoticeBanner(
                text = viewing.error,
                tone = BannerTone.Error,
                modifier = Modifier.testTag("memories.view.error"),
            )
            OutlinedButton(onClick = onRetry, modifier = Modifier.testTag("memories.view.retry")) {
                Text("重试")
            }
        } else if (body == null) {
            NoticeBanner(text = "正在读取正文…", tone = BannerTone.Info)
        } else {
            MarkdownText(
                markdown = body,
                renderer = renderer,
                modifier = Modifier
                    .fillMaxWidth()
                    .testTag("memories.view.body"),
            )
        }
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(SpacingSm, Alignment.End),
        ) {
            OutlinedButton(onClick = onDelete, modifier = Modifier.testTag("memories.view.delete")) {
                Text("删除", color = Danger)
            }
            Button(
                onClick = onEdit,
                enabled = body != null,
                colors = ButtonDefaults.buttonColors(containerColor = Primary),
                modifier = Modifier.testTag("memories.view.edit"),
            ) {
                Text("编辑")
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun MemoryFormSheet(
    uiState: MemoryListUiState,
    onDismiss: () -> Unit,
    onChange: ((AgentMemoryDraft) -> AgentMemoryDraft) -> Unit,
    onSubmit: () -> Unit,
) {
    val form = uiState.form
    val editing = uiState.editingPath != null
    MemorySheet(tag = "memories.formSheet", onDismiss = onDismiss) {
        Text(if (editing) "编辑记忆" else "新建记忆", style = MaterialTheme.typography.titleMedium)
        if (editing) {
            Text(
                "手动修改后，这条记忆关联的来源会话记录会被清空。",
                style = MaterialTheme.typography.bodySmall,
                color = TextMuted,
            )
        }
        OutlinedTextField(
            value = form.name,
            onValueChange = { value -> onChange { it.copy(name = value) } },
            label = { Text("名称") },
            singleLine = true,
            modifier = Modifier
                .fillMaxWidth()
                .testTag("memories.form.name"),
        )
        OutlinedTextField(
            value = form.summary,
            onValueChange = { value -> onChange { it.copy(summary = value) } },
            label = { Text("摘要（一句话说明，用于 AI 检索）") },
            modifier = Modifier
                .fillMaxWidth()
                .testTag("memories.form.summary"),
        )
        Text("类别", style = MaterialTheme.typography.titleSmall)
        FlowRow(horizontalArrangement = Arrangement.spacedBy(SpacingXs)) {
            agentMemoryCategories.forEach { option ->
                FilterChip(
                    selected = form.category == option.value,
                    onClick = { onChange { it.copy(category = option.value) } },
                    label = { Text(option.label) },
                    modifier = Modifier.testTag("memories.form.category.${option.value}"),
                )
            }
        }
        agentMemoryCategories.firstOrNull { it.value == form.category }?.let { option ->
            Text(option.hint, style = MaterialTheme.typography.bodySmall, color = TextMuted)
        }
        OutlinedTextField(
            value = form.scope,
            onValueChange = { value -> onChange { it.copy(scope = value) } },
            label = { Text("范围（global 表示所有对话）") },
            singleLine = true,
            modifier = Modifier
                .fillMaxWidth()
                .testTag("memories.form.scope"),
        )
        OutlinedTextField(
            value = form.body,
            onValueChange = { value -> onChange { it.copy(body = value) } },
            label = { Text("正文（Markdown）") },
            minLines = 5,
            modifier = Modifier
                .fillMaxWidth()
                .testTag("memories.form.body"),
        )
        if (!uiState.formError.isNullOrBlank()) {
            NoticeBanner(text = uiState.formError.orEmpty(), tone = BannerTone.Error)
        }
        Button(
            onClick = onSubmit,
            enabled = !uiState.submitting,
            colors = ButtonDefaults.buttonColors(containerColor = Primary),
            modifier = Modifier
                .fillMaxWidth()
                .testTag("memories.form.submit"),
        ) {
            Text(if (uiState.submitting) "保存中…" else "保存")
        }
    }
}

@OptIn(ExperimentalComposeUiApi::class, ExperimentalMaterial3Api::class)
@Composable
private fun MemorySheet(
    tag: String,
    onDismiss: () -> Unit,
    content: @Composable () -> Unit,
) {
    val scrollState = rememberScrollState()
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    var contentHeightPx by remember { mutableIntStateOf(0) }
    SyncExpandedBottomSheetOnHeightChange(
        sheetState = sheetState,
        contentHeightPx = contentHeightPx,
    )
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = Card,
        contentWindowInsets = { WindowInsets.statusBars },
        dragHandle = {
            BottomSheetDefaults.DragHandle(modifier = Modifier.testTag("$tag.dragHandle"))
        },
        modifier = Modifier
            .semantics { testTagsAsResourceId = true }
            .testTag(tag),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .onSizeChanged { contentHeightPx = it.height }
                .windowInsetsPadding(WindowInsets.ime.union(WindowInsets.navigationBars))
                .verticalScroll(scrollState)
                .padding(start = 20.dp, end = 20.dp, top = 8.dp, bottom = 16.dp),
            verticalArrangement = Arrangement.spacedBy(SpacingMd),
        ) {
            content()
        }
    }
}
