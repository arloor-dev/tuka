package com.arloor.tuka.feature.schedules

import com.arloor.tuka.feature.agent.formatPauseReason
import com.arloor.tuka.feature.agent.formatQueueState

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.PressInteraction
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.ExperimentalMaterialApi
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Schedule
import androidx.compose.material.pullrefresh.PullRefreshIndicator
import androidx.compose.material.pullrefresh.pullRefresh
import androidx.compose.material.pullrefresh.rememberPullRefreshState
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.BottomSheetDefaults
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TimePicker
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.material3.rememberTimePickerState
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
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
import com.arloor.tuka.core.agent.AgentSchedule
import com.arloor.tuka.core.agent.agentScheduleStatusLabel
import com.arloor.tuka.core.util.formatDateTime
import com.arloor.tuka.ui.BannerTone
import com.arloor.tuka.ui.Background
import com.arloor.tuka.ui.Border
import com.arloor.tuka.ui.Card
import com.arloor.tuka.ui.Danger
import com.arloor.tuka.ui.LocalStockColors
import com.arloor.tuka.ui.NoticeBanner
import com.arloor.tuka.ui.PageHorizontalPadding
import com.arloor.tuka.ui.PageTopBar
import com.arloor.tuka.ui.Primary
import com.arloor.tuka.ui.SectionCard
import com.arloor.tuka.ui.SpacingLg
import com.arloor.tuka.ui.SpacingMd
import com.arloor.tuka.ui.SpacingSm
import com.arloor.tuka.ui.SpacingXs
import com.arloor.tuka.ui.SyncExpandedBottomSheetOnHeightChange
import com.arloor.tuka.ui.TextMuted
import com.arloor.tuka.ui.TextPrimary
import com.arloor.tuka.ui.TextSubtle

private val kindOptions = listOf("daily" to "每天", "weekdays" to "工作日", "weekly" to "每周")
private val weekdayOptions = listOf(
    1 to "周一",
    2 to "周二",
    3 to "周三",
    4 to "周四",
    5 to "周五",
    6 to "周六",
    0 to "周日",
)

@OptIn(ExperimentalMaterial3Api::class, ExperimentalComposeUiApi::class, ExperimentalMaterialApi::class)
@Composable
fun ScheduleListScreen(
    viewModel: ScheduleListViewModel,
    onBack: () -> Unit,
    onOpenTargetManager: (() -> Unit)? = null,
) {
    val uiState by viewModel.uiState.collectState()
    val pullRefreshState = rememberPullRefreshState(
        refreshing = uiState.loading && uiState.loaded,
        onRefresh = { viewModel.load(force = true) },
    )

    LaunchedEffect(Unit) { viewModel.load() }

    Box(
        modifier = Modifier
            .fillMaxSize()
            .semantics { testTagsAsResourceId = true }
            .testTag("schedules.screen"),
    ) {
        Column(modifier = Modifier.fillMaxSize()) {
            PageTopBar(
                title = "定时任务",
                onBack = onBack,
                backTestTag = "schedules.back",
                modifier = Modifier.statusBarsPadding(),
                actions = {
                    Button(
                        onClick = { viewModel.openCreate() },
                        colors = ButtonDefaults.buttonColors(containerColor = Primary),
                        contentPadding = PaddingValues(horizontal = SpacingMd, vertical = 6.dp),
                        modifier = Modifier.testTag("schedules.create"),
                    ) {
                        Text("新建")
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
                    modifier = Modifier
                        .fillMaxSize()
                        .navigationBarsPadding()
                        .padding(horizontal = PageHorizontalPadding),
                    contentPadding = PaddingValues(top = SpacingMd, bottom = SpacingLg),
                    verticalArrangement = Arrangement.spacedBy(SpacingMd),
                ) {
                    item {
                        Text(
                            "到点后自动运行，也可立即执行；结果会写入会话列表，已绑定飞书时同步推送到飞书私聊。",
                            style = MaterialTheme.typography.bodySmall,
                            color = TextMuted,
                        )
                    }

        if (!uiState.feishuBound && uiState.loaded) {
            item {
                NoticeBanner(
                    text = "尚未绑定飞书。任务仍可正常启用和执行，结果会保存在会话列表中；如需同步推送到飞书私聊，请在飞书私聊发送 /bind。",
                    tone = BannerTone.Info,
                )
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
                                modifier = Modifier.testTag("schedules.switchTarget"),
                            ) {
                                Text("切换目标")
                            }
                        }
                    }
                }
            }
        }

        if (!uiState.notice.isNullOrBlank()) {
            item {
                NoticeBanner(text = uiState.notice.orEmpty(), tone = BannerTone.Info)
            }
        }

        if (uiState.loading && uiState.schedules.isEmpty()) {
            item { NoticeBanner(text = "正在加载定时任务…", tone = BannerTone.Info) }
        }

        if (uiState.loaded && uiState.schedules.isEmpty() && uiState.error.isNullOrBlank()) {
            item {
                SectionCard {
                    Column(
                        modifier = Modifier.fillMaxWidth(),
                        verticalArrangement = Arrangement.spacedBy(SpacingSm),
                    ) {
                        Text("还没有定时任务", style = MaterialTheme.typography.titleSmall)
                        Text(
                            "可以安排每个工作日的早报，或收盘后自动复盘。结果会写入会话列表，已绑定飞书时同步推送到飞书私聊。",
                            style = MaterialTheme.typography.bodyMedium,
                            color = TextMuted,
                        )
                        Button(
                            onClick = { viewModel.openCreate() },
                            colors = ButtonDefaults.buttonColors(containerColor = Primary),
                            modifier = Modifier.testTag("schedules.emptyCreate"),
                        ) {
                            Text("创建第一个任务")
                        }
                    }
                }
            }
        }

        items(uiState.schedules.size) { index ->
            val item = uiState.schedules[index]
            ScheduleCard(
                item = item,
                toggling = uiState.togglingId == item.id,
                running = uiState.runningId == item.id || item.lastStatus == "running",
                onToggle = { enabled -> viewModel.toggleEnabled(item, enabled) },
                onRun = { viewModel.runNow(item) },
                onEdit = { viewModel.openEdit(item) },
                onCopy = { viewModel.openCopy(item) },
                onDelete = { viewModel.askDelete(item) },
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

    if (uiState.formOpen) {
        key(uiState.formEpoch) {
            val formEpoch = uiState.formEpoch
            ScheduleFormSheet(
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
            title = { Text("删除定时任务") },
            text = { Text("确定删除「${target.name}」？已生成的会话记录和已发送到飞书的消息不会被删除。") },
            confirmButton = {
                TextButton(
                    onClick = { viewModel.confirmDelete() },
                    enabled = !uiState.deleting,
                    modifier = Modifier.testTag("schedules.deleteConfirm"),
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
private fun ScheduleCard(
    item: AgentSchedule,
    toggling: Boolean,
    running: Boolean,
    onToggle: (Boolean) -> Unit,
    onRun: () -> Unit,
    onEdit: () -> Unit,
    onCopy: () -> Unit,
    onDelete: () -> Unit,
) {
    SectionCard(
        modifier = Modifier
            .clickable(onClick = onEdit)
            .testTag("schedules.card.${item.id}"),
    ) {
        Column(verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Row(
                        horizontalArrangement = Arrangement.spacedBy(SpacingXs),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            item.name,
                            style = MaterialTheme.typography.titleSmall.copy(fontWeight = FontWeight.SemiBold),
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f, fill = false),
                        )
                        StatusChip(status = item.lastStatus)
                    }
                    Text(item.scheduleLabel, style = MaterialTheme.typography.bodySmall, color = Primary)
                }
                Column(horizontalAlignment = Alignment.End) {
                    Text(
                        if (item.enabled) "已启用" else "已关闭",
                        style = MaterialTheme.typography.labelSmall,
                        color = TextMuted,
                    )
                    Switch(
                        checked = item.enabled,
                        onCheckedChange = onToggle,
                        enabled = !toggling,
                        colors = scheduleSwitchColors(),
                        modifier = Modifier.testTag("schedules.toggle.${item.id}"),
                    )
                }
            }
            Text(
                item.prompt,
                style = MaterialTheme.typography.bodyMedium,
                color = TextPrimary,
                maxLines = 3,
                overflow = TextOverflow.Ellipsis,
            )
            Text(
                "下次 ${formatDateTime(item.nextRunAt)}",
                style = MaterialTheme.typography.bodySmall,
                color = TextMuted,
            )
            item.pendingOccurrences.forEachIndexed { index, occurrence ->
                val pause = formatPauseReason(occurrence.pauseReason)
                val state = formatQueueState(occurrence.state)
                Text(
                    text = "待执行任务 ${index + 1} · $state" + if (pause.isBlank()) "" else " · 已暂停（$pause）",
                    style = MaterialTheme.typography.bodySmall,
                    color = if (pause.isBlank()) Primary else Danger,
                )
            }
            if (item.lastStatus == "error" && !item.lastError.isNullOrBlank()) {
                Text(item.lastError, style = MaterialTheme.typography.bodySmall, color = Danger)
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(SpacingSm, Alignment.End),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Button(
                    onClick = onRun,
                    enabled = !running,
                    colors = ButtonDefaults.buttonColors(containerColor = Primary),
                    contentPadding = PaddingValues(horizontal = SpacingMd, vertical = 6.dp),
                    modifier = Modifier.testTag("schedules.run.${item.id}"),
                ) {
                    Text(if (running) "执行中…" else "立即执行")
                }
                OutlinedButton(
                    onClick = onEdit,
                    contentPadding = PaddingValues(horizontal = SpacingMd, vertical = 6.dp),
                    modifier = Modifier.testTag("schedules.edit.${item.id}"),
                ) {
                    Text("编辑")
                }
                var menuExpanded by remember { mutableStateOf(false) }
                Box {
                    IconButton(
                        onClick = { menuExpanded = true },
                        modifier = Modifier.testTag("schedules.more.${item.id}"),
                    ) {
                        Icon(
                            imageVector = Icons.Filled.MoreVert,
                            contentDescription = "更多操作",
                            tint = TextSubtle,
                        )
                    }
                    DropdownMenu(
                        expanded = menuExpanded,
                        onDismissRequest = { menuExpanded = false },
                        containerColor = Card,
                    ) {
                        DropdownMenuItem(
                            text = { Text("复制", color = TextPrimary) },
                            onClick = {
                                menuExpanded = false
                                onCopy()
                            },
                            modifier = Modifier.testTag("schedules.copy.${item.id}"),
                        )
                        DropdownMenuItem(
                            text = { Text("删除", color = Danger) },
                            onClick = {
                                menuExpanded = false
                                onDelete()
                            },
                            modifier = Modifier.testTag("schedules.delete.${item.id}"),
                        )
                    }
                }
            }
        }
    }
}

@OptIn(
    ExperimentalLayoutApi::class,
    ExperimentalComposeUiApi::class,
    ExperimentalMaterial3Api::class,
)
@Composable
private fun ScheduleFormSheet(
    uiState: ScheduleListUiState,
    onDismiss: () -> Unit,
    onChange: ((ScheduleFormState) -> ScheduleFormState) -> Unit,
    onSubmit: () -> Unit,
) {
    val form = uiState.form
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
            BottomSheetDefaults.DragHandle(modifier = Modifier.testTag("schedules.form.dragHandle"))
        },
        modifier = Modifier
            .semantics { testTagsAsResourceId = true }
            .testTag("schedules.formSheet"),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .onSizeChanged { contentHeightPx = it.height }
                .windowInsetsPadding(WindowInsets.ime.union(WindowInsets.navigationBars))
                .verticalScroll(scrollState)
                .padding(horizontal = 20.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(SpacingMd),
        ) {
            Text(
                if (uiState.editingId == null) "新建定时任务" else "编辑定时任务",
                style = MaterialTheme.typography.titleMedium,
            )
            Text(
                "运行结果会写入会话列表；若已绑定飞书，会以飞书卡片同步发送到私聊。",
                style = MaterialTheme.typography.bodySmall,
                color = TextMuted,
            )
            OutlinedTextField(
                value = form.name,
                onValueChange = { value -> onChange { it.copy(name = value) } },
                label = { Text("名称") },
                singleLine = true,
                modifier = Modifier
                    .fillMaxWidth()
                    .testTag("schedules.form.name"),
            )
            OutlinedTextField(
                value = form.prompt,
                onValueChange = { value -> onChange { it.copy(prompt = value) } },
                label = { Text("指令") },
                minLines = 4,
                modifier = Modifier
                    .fillMaxWidth()
                    .testTag("schedules.form.prompt"),
            )
            Text("重复", style = MaterialTheme.typography.titleSmall)
            FlowRow(horizontalArrangement = Arrangement.spacedBy(SpacingXs)) {
                kindOptions.forEach { (value, label) ->
                    FilterChip(
                        selected = form.scheduleKind == value,
                        onClick = { onChange { it.copy(scheduleKind = value) } },
                        label = { Text(label) },
                    )
                }
            }
            if (form.scheduleKind == "weekly") {
                Text("星期", style = MaterialTheme.typography.titleSmall)
                FlowRow(horizontalArrangement = Arrangement.spacedBy(SpacingXs)) {
                    weekdayOptions.forEach { (value, label) ->
                        FilterChip(
                            selected = form.weekday == value,
                            onClick = { onChange { it.copy(weekday = value) } },
                            label = { Text(label) },
                        )
                    }
                }
            }
            ScheduleTimeField(
                timeOfDay = form.timeOfDay,
                onTimeChange = { next ->
                    onChange { it.copy(timeOfDay = next, timeEdited = true) }
                },
            )
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.SpaceBetween,
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(if (uiState.editingId == null) "创建后立即启用" else "启用任务")
                    Text(
                        if (uiState.feishuBound) {
                            "启用后会按时间自动执行，并同步推送到飞书。"
                        } else {
                            "启用后会按时间自动执行，结果保存在会话列表中。"
                        },
                        style = MaterialTheme.typography.bodySmall,
                        color = TextMuted,
                    )
                }
                Switch(
                    checked = form.enabled,
                    onCheckedChange = { enabled -> onChange { it.copy(enabled = enabled) } },
                    colors = scheduleSwitchColors(),
                    modifier = Modifier.testTag("schedules.form.enabled"),
                )
            }
            if (!uiState.formError.isNullOrBlank()) {
                NoticeBanner(text = uiState.formError.orEmpty(), tone = BannerTone.Error)
            }
            Button(
                onClick = onSubmit,
                enabled = !uiState.submitting,
                colors = ButtonDefaults.buttonColors(containerColor = Primary),
                modifier = Modifier
                    .fillMaxWidth()
                    .testTag("schedules.form.submit"),
            ) {
                Text(if (uiState.submitting) "保存中…" else "保存")
            }
            Spacer(modifier = Modifier.height(8.dp))
        }
    }
}

@Composable
private fun scheduleSwitchColors() = SwitchDefaults.colors(
    checkedThumbColor = Card,
    checkedTrackColor = Primary,
    checkedBorderColor = Primary,
    uncheckedThumbColor = TextMuted,
    uncheckedTrackColor = Background,
    uncheckedBorderColor = Border,
    disabledCheckedThumbColor = Card.copy(alpha = 0.7f),
    disabledCheckedTrackColor = Primary.copy(alpha = 0.45f),
    disabledCheckedBorderColor = Primary.copy(alpha = 0.45f),
    disabledUncheckedThumbColor = TextMuted.copy(alpha = 0.45f),
    disabledUncheckedTrackColor = Background.copy(alpha = 0.7f),
    disabledUncheckedBorderColor = Border.copy(alpha = 0.7f),
)

@Composable
private fun StatusChip(status: String?) {
    val isDark = LocalStockColors.current.isDark
    val (background, foreground) = if (isDark) {
        when (status) {
            "success" -> Color(0xFF15382B) to Color(0xFF6EE7B7)
            "error" -> Color(0xFF3E1C1B) to Color(0xFFFCA5A5)
            "running" -> Color(0xFF232B52) to Color(0xFFA5B4FC)
            "skipped" -> Color(0xFF3E2F14) to Color(0xFFFCD34D)
            else -> Color(0xFF262B36) to Color(0xFFD1D5DB)
        }
    } else {
        when (status) {
            "success" -> Color(0xFFECFDF5) to Color(0xFF047857)
            "error" -> Color(0xFFFEF2F2) to Color(0xFFB91C1C)
            "running" -> Color(0xFFEEF2FF) to Color(0xFF4338CA)
            "skipped" -> Color(0xFFFFFBEB) to Color(0xFFB45309)
            else -> Color(0xFFF3F4F6) to Color(0xFF4B5563)
        }
    }
    Box(
        modifier = Modifier
            .clip(RoundedCornerShape(999.dp))
            .background(background)
            .padding(horizontal = 8.dp, vertical = 2.dp),
    ) {
        Text(
            agentScheduleStatusLabel(status),
            style = MaterialTheme.typography.labelSmall,
            color = foreground,
        )
    }
}

private fun parseTimeOfDay(value: String): Pair<Int, Int> {
    val parts = value.split(":")
    val hour = parts.getOrNull(0)?.toIntOrNull()?.coerceIn(0, 23) ?: 8
    val minute = parts.getOrNull(1)?.toIntOrNull()?.coerceIn(0, 59) ?: 30
    return hour to minute
}

private fun formatTimeOfDay(hour: Int, minute: Int): String = "%02d:%02d".format(hour, minute)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ScheduleTimeField(
    timeOfDay: String,
    onTimeChange: (String) -> Unit,
) {
    var showPicker by remember { mutableStateOf(false) }
    val (hour, minute) = parseTimeOfDay(timeOfDay)
    val interactionSource = remember { MutableInteractionSource() }
    LaunchedEffect(interactionSource) {
        interactionSource.interactions.collect { interaction ->
            if (interaction is PressInteraction.Release) {
                showPicker = true
            }
        }
    }
    OutlinedTextField(
        value = timeOfDay,
        onValueChange = {},
        readOnly = true,
        singleLine = true,
        label = { Text("时间") },
        trailingIcon = {
            Icon(Icons.Filled.Schedule, contentDescription = "选择时间")
        },
        interactionSource = interactionSource,
        modifier = Modifier
            .fillMaxWidth()
            .testTag("schedules.form.time"),
    )
    if (showPicker) {
        val pickerState = rememberTimePickerState(
            initialHour = hour,
            initialMinute = minute,
            is24Hour = true,
        )
        Dialog(
            onDismissRequest = { showPicker = false },
            properties = DialogProperties(usePlatformDefaultWidth = false),
        ) {
            Surface(
                shape = MaterialTheme.shapes.extraLarge,
                tonalElevation = 6.dp,
                modifier = Modifier.testTag("schedules.form.timePicker"),
            ) {
                Column(modifier = Modifier.padding(24.dp)) {
                    Text(
                        "选择时间",
                        style = MaterialTheme.typography.labelLarge,
                        color = TextMuted,
                    )
                    Spacer(modifier = Modifier.height(16.dp))
                    TimePicker(state = pickerState)
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.End,
                    ) {
                        TextButton(onClick = { showPicker = false }) {
                            Text("取消")
                        }
                        TextButton(
                            onClick = {
                                onTimeChange(formatTimeOfDay(pickerState.hour, pickerState.minute))
                                showPicker = false
                            },
                            modifier = Modifier.testTag("schedules.form.timeConfirm"),
                        ) {
                            Text("确定")
                        }
                    }
                }
            }
        }
    }
}
