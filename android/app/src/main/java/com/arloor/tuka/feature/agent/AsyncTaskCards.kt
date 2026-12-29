package com.arloor.tuka.feature.agent

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.ArrowDownward
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.FolderOpen
import androidx.compose.material.icons.filled.History
import androidx.compose.material.icons.filled.Image
import androidx.compose.material.icons.filled.Terminal
import androidx.compose.material3.BottomSheetDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.LifecycleStartEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.arloor.tuka.core.agent.AsyncTaskTail
import com.arloor.tuka.core.agent.AsyncTaskView
import com.arloor.tuka.core.agent.TukaTarget
import com.arloor.tuka.core.network.ApiException
import com.arloor.tuka.ui.Border
import com.arloor.tuka.ui.Card
import com.arloor.tuka.ui.CardVariant
import com.arloor.tuka.ui.Danger
import com.arloor.tuka.ui.DangerBg
import com.arloor.tuka.ui.LoadingSpinner
import com.arloor.tuka.ui.LocalStockColors
import com.arloor.tuka.ui.PageHorizontalPadding
import com.arloor.tuka.ui.Primary
import com.arloor.tuka.ui.PrimaryContainer
import com.arloor.tuka.ui.SmallCornerRadius
import com.arloor.tuka.ui.SpacingMd
import com.arloor.tuka.ui.SpacingSm
import com.arloor.tuka.ui.SpacingXs
import com.arloor.tuka.ui.Success
import com.arloor.tuka.ui.SuccessBg
import com.arloor.tuka.ui.SyncExpandedBottomSheetOnHeightChange
import com.arloor.tuka.ui.TextMuted
import com.arloor.tuka.ui.TextPrimary
import com.arloor.tuka.ui.TextSubtle
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.channelFlow
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.flowOf
import kotlinx.coroutines.flow.mapNotNull
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import java.util.Locale

internal const val OPEN_BACKGROUND_TASK_LIST = "__list__"
private const val INITIAL_LOG_PAGE_BYTES = 65_536
private const val MAX_DISPLAY_LOG_CHARS = 131_072

internal val LocalTaskLabels = compositionLocalOf<Map<String, String>> { emptyMap() }
internal val LocalOpenBackgroundTask = compositionLocalOf<((String) -> Unit)?> { null }

private val statuses = mapOf(
    "queued" to "排队中",
    "reserved" to "已提交",
    "running" to "后台运行",
    "cancelling" to "正在停止",
    "cancelled" to "已取消",
    "partial" to "部分完成",
    "succeeded" to "已完成",
    "failed" to "失败",
    "timed_out" to "已超时",
    "interrupted" to "已中断",
)

private val TerminalSurfaceLight = Color(0xFF141821)
private val TerminalSurfaceDark = Color(0xFF0B0E14)
private val TerminalTextPrimary = Color(0xFFE6EAF2)
private val TerminalTextMuted = Color(0xFF8C96AA)
private val TerminalWarningColor = Color(0xFFF59E0B)

// Collect before the initial fetch. Conflation leaves one pending read if SSE
// advances during a request, without cancelling it or resetting its cursor.
internal fun Flow<AsyncTaskView?>.tailSignals(sid: String, id: String, stderr: Boolean) = channelFlow {
    var bytes = 0L
    var revision = -1L
    launch(start = CoroutineStart.UNDISPATCHED) {
        collect { task ->
            if (task == null) {
                trySend(Unit) // reconnect
            } else if (task.sessionId == sid && task.taskId == id) {
                val offset = if (stderr) task.stderrBytes else task.stdoutBytes
                if (offset > bytes || task.revision > revision) {
                    bytes = maxOf(bytes, offset)
                    revision = maxOf(revision, task.revision)
                    trySend(Unit)
                }
            }
        }
    }
    while (isActive) {
        send(Unit)
        delay(15_000) // dropped SSE frame fallback only
    }
}.conflate()

internal enum class ShellStreamState(val label: String, val hint: String) {
    Loading("连接中", "正在读取终端状态…"),
    Waiting("等待结果", "等待命令启动或结果同步"),
    Live("前台运行", "已连接到实时输出"),
    Retry("重试中", "暂时无法读取实时输出，正在重试"),
}

internal fun shellStreamState(error: Throwable?): ShellStreamState = when {
    error == null -> ShellStreamState.Live
    // The live buffer is missing both before startup and after exit.
    error is ApiException && error.statusCode == 404 -> ShellStreamState.Waiting
    else -> ShellStreamState.Retry
}

internal fun Flow<AgentViewModel.InlineShellSignal?>.inlineShellSignals(
    sid: String,
    invocationId: String,
    callId: String,
    stderr: Boolean,
) = channelFlow {
    // The first registration can have zero bytes (a silent command).
    var bytes = -1L
    launch(start = CoroutineStart.UNDISPATCHED) {
        collect { sig ->
            if (sig == null) {
                trySend(Unit)
            } else if (sig.sessionId == sid && sig.invocationId == invocationId && sig.callId == callId) {
                val offset = if (stderr) sig.stderrBytes else sig.stdoutBytes
                if (offset > bytes) {
                    bytes = offset
                    trySend(Unit)
                }
            }
        }
    }
    while (isActive) {
        send(Unit)
        delay(3_000)
    }
}.conflate()

private val shotName = Regex("[a-f0-9-]{36}\\.(png|jpe?g|webp|gif)")

internal fun AsyncTaskTail.gallery(): List<ViewerImage> {
    val prefix = "/__tuka_async__/${task.sessionId}/${task.taskId}/"
    return result?.screenshots.orEmpty().filter {
        it.startsWith(prefix) && shotName.matches(it.removePrefix(prefix))
    }.takeLast(32).mapIndexed { index, path -> ViewerImage(path, "后台任务截图 ${index + 1}") }
}

internal fun compactTaskCommandPreview(task: AsyncTaskView, maxChars: Int = 56): String {
    val raw = task.command.ifBlank { task.action }.replace(Regex("\\s+"), " ").trim()
    if (raw.isEmpty()) return ""
    return if (raw.length <= maxChars) raw else raw.take(maxChars - 1) + "…"
}

internal fun sortBackgroundTasks(tasks: List<AsyncTaskView>): List<AsyncTaskView> =
    tasks.sortedWith(
        compareBy<AsyncTaskView> { it.finishedAt != null }
            .thenByDescending { it.startedAt }
            .thenByDescending { it.revision },
    )

// The list is paged. An explicit link can target a task outside the first page.
internal fun resolveShellTask(
    rows: List<AsyncTaskView>,
    sid: String,
    id: String,
    detail: AsyncTaskView?,
): AsyncTaskView? {
    fun matches(task: AsyncTaskView) = task.sessionId == sid && task.taskId == id && task.tool == "shell"
    val listed = rows.firstOrNull(::matches)
    val fetched = detail?.takeIf(::matches) ?: return listed
    if (listed == null) return fetched
    if (listed.finishedAt != null && fetched.finishedAt == null) return listed
    if (fetched.finishedAt != null && listed.finishedAt == null) return fetched
    return if (listed.revision > fetched.revision) listed else fetched
}

internal fun formatTaskByteCount(bytes: Long): String {
    if (bytes <= 0L) return ""
    return when {
        bytes < 1024L -> "${bytes}B"
        bytes < 1024L * 1024L -> String.format(Locale.US, "%.1fK", bytes / 1024.0)
        else -> String.format(Locale.US, "%.1fM", bytes / (1024.0 * 1024.0))
    }
}

private fun statusLabelOf(status: String): String = statuses[status] ?: status

private fun formatTaskElapsed(task: AsyncTaskView, nowMs: Long): String {
    if (task.startedAt <= 0L) return ""
    val end = task.finishedAt ?: nowMs
    val elapsed = (end - task.startedAt).coerceAtLeast(0L)
    return formatElapsedMs(elapsed)
}

@OptIn(ExperimentalMaterial3Api::class, ExperimentalComposeUiApi::class)
@Composable
internal fun AsyncTaskCards(
    vm: AgentViewModel,
    target: TukaTarget,
    sid: String,
    labels: MutableMap<String, String>,
    knownTasks: MutableMap<String, AsyncTaskView> = remember { mutableMapOf() },
    showShots: (List<ViewerImage>) -> Unit,
    requestedTaskId: String? = null,
    onConsumeRequestedTask: () -> Unit = {},
    foregroundShell: ForegroundShellRequest? = null,
    onConsumeForegroundShell: () -> Unit = {},
    onTaskCountChanged: (total: Int, active: Int) -> Unit = { _, _ -> },
) {
    val scope = rememberCoroutineScope()
    var rows by remember { mutableStateOf(emptyList<AsyncTaskView>()) }
    var sheetOpen by remember { mutableStateOf(false) }
    var selectedId by remember { mutableStateOf("") }
    var stderr by remember { mutableStateOf(false) }
    var detail by remember(selectedId, sheetOpen) { mutableStateOf<AsyncTaskView?>(null) }
    var shots by remember(selectedId, stderr, sheetOpen) { mutableStateOf(emptyList<ViewerImage>()) }
    var text by remember(selectedId, stderr, sheetOpen) { mutableStateOf("") }
    var loadedFrom by remember(selectedId, stderr, sheetOpen) { mutableLongStateOf(0L) }
    var availableFrom by remember(selectedId, stderr, sheetOpen) { mutableLongStateOf(0L) }
    var logTruncated by remember(selectedId, stderr, sheetOpen) { mutableStateOf(false) }
    var logsExpired by remember(selectedId, stderr, sheetOpen) { mutableStateOf(false) }
    var loadingEarlier by remember(selectedId, stderr, sheetOpen) { mutableStateOf(false) }
    var loadingOutput by remember(selectedId, stderr, sheetOpen) { mutableStateOf(sheetOpen) }
    var outputError by remember(selectedId, stderr, sheetOpen) { mutableStateOf(false) }
    var visible by remember { mutableStateOf(false) }
    var refreshNonce by remember { mutableStateOf(0) }
    val updates by vm.asyncUpdates.collectAsStateWithLifecycle()

    // Foreground inline shell sheet state
    var activeForegroundShell by remember { mutableStateOf<ForegroundShellRequest?>(null) }
    var fgStderr by remember(activeForegroundShell?.invocationId, activeForegroundShell?.callId) { mutableStateOf(false) }
    var fgText by remember(activeForegroundShell?.invocationId, activeForegroundShell?.callId, fgStderr) { mutableStateOf("") }
    var fgStdoutBytes by remember(activeForegroundShell?.invocationId, activeForegroundShell?.callId) { mutableLongStateOf(0L) }
    var fgStderrBytes by remember(activeForegroundShell?.invocationId, activeForegroundShell?.callId) { mutableLongStateOf(0L) }
    var fgLoadedFrom by remember(activeForegroundShell?.invocationId, activeForegroundShell?.callId, fgStderr) { mutableLongStateOf(0L) }
    var fgStream by remember(activeForegroundShell?.invocationId, activeForegroundShell?.callId, fgStderr) { mutableStateOf(ShellStreamState.Loading) }

    LifecycleStartEffect(Unit) {
        visible = true
        onStopOrDispose { visible = false }
    }

    LaunchedEffect(requestedTaskId) {
        val targetId = requestedTaskId?.trim().orEmpty()
        if (targetId.isNotEmpty()) {
            activeForegroundShell = null
            if (targetId == OPEN_BACKGROUND_TASK_LIST) {
                selectedId = rows.firstOrNull()?.taskId.orEmpty()
            } else {
                selectedId = targetId
            }
            stderr = false
            sheetOpen = true
            refreshNonce += 1
            onConsumeRequestedTask()
        }
    }

    LaunchedEffect(foregroundShell) {
        val req = foregroundShell ?: return@LaunchedEffect
        sheetOpen = false
        activeForegroundShell = req
        fgStderr = false
        fgStdoutBytes = req.stdout.toByteArray().size.toLong()
        fgStderrBytes = req.stderr.toByteArray().size.toLong()
        fgText = req.stdout
        fgLoadedFrom = 0L
        onConsumeForegroundShell()
    }

    LaunchedEffect(visible, updates, refreshNonce) {
        while (visible && isActive) {
            val result = runCatching { vm.readTasks(target, sid) }.getOrNull()
            if (result != null && isActive) {
                val merged = result.filter { it.sessionId == sid && it.tool == "shell" }.map { task ->
                    val old = rows.find { it.taskId == task.taskId }
                    if (old != null && (old.revision > task.revision || (old.finishedAt != null && task.finishedAt == null))) {
                        old
                    } else {
                        task
                    }
                }
                val sorted = sortBackgroundTasks(merged)
                rows = sorted
                if (sheetOpen && selectedId.isEmpty() && sorted.isNotEmpty()) {
                    selectedId = sorted.first().taskId
                }
                val validIds = sorted.mapTo(HashSet(sorted.size)) { it.taskId }
                labels.keys.filter { it !in validIds }.forEach { labels.remove(it) }
                knownTasks.keys.filter { it !in validIds }.forEach { knownTasks.remove(it) }
                for (row in sorted) {
                    val nextLabel = statusLabelOf(row.status)
                    if (labels[row.taskId] != nextLabel) labels[row.taskId] = nextLabel
                    if (knownTasks[row.taskId] != row) knownTasks[row.taskId] = row
                }
                onTaskCountChanged(sorted.size, sorted.count { it.finishedAt == null })
            }
            delay(15_000)
        }
    }

    val active = remember(rows) { rows.filter { it.finishedAt == null } }
    val selected = remember(rows, sid, selectedId, detail) {
        resolveShellTask(rows, sid, selectedId, detail)
    }
    val sheetRows = remember(rows, selected) {
        when {
            selected == null -> rows
            rows.none { it.taskId == selected.taskId } -> listOf(selected) + rows
            else -> rows.map { if (it.taskId == selected.taskId) selected else it }
        }
    }

    // Read by the requested ID even before the list arrives or when it no longer contains the task.
    val listed = rows.find { it.taskId == selectedId }
    LaunchedEffect(visible, sheetOpen, selectedId, stderr, listed != null, listed?.finishedAt) {
        if (!visible || !sheetOpen || selectedId.isBlank()) {
            loadingOutput = false
            return@LaunchedEffect
        }
        val id = selectedId
        val readStderr = stderr
        var cursor: Long? = null
        var tail = ""
        loadingOutput = true
        val signals = if (selected?.finishedAt != null) {
            flowOf(Unit)
        } else {
            vm.asyncOutput.tailSignals(sid, id, readStderr)
        }
        signals.first {
            val chunk = runCatching {
                val data = vm.readTaskTail(
                    target = target,
                    sid = sid,
                    id = id,
                    stderr = readStderr,
                    cursor = cursor,
                    limit = INITIAL_LOG_PAGE_BYTES,
                    alignLine = cursor == null,
                )
                check(data.task.taskId == id && data.task.sessionId == sid && data.task.tool == "shell")
                // A burst may have produced a single SSE frame. Catch up once
                // instead of waiting for another frame that might never arrive.
                if (cursor != null && data.next < data.totalBytes && data.next > data.from) {
                    vm.readTaskTail(
                        target = target,
                        sid = sid,
                        id = id,
                        stderr = readStderr,
                        cursor = data.resumeCursor,
                        limit = INITIAL_LOG_PAGE_BYTES,
                        alignLine = false,
                    ).let { last ->
                        check(last.task.taskId == id && last.task.sessionId == sid && last.task.tool == "shell")
                        if (last.from == data.next && !last.gap) {
                            last.copy(from = data.from, gap = data.gap, text = data.text + last.text)
                        } else {
                            last
                        }
                    }
                } else {
                    data
                }
            }.getOrNull()
            if (!isActive || id != selectedId || stderr != readStderr) return@first true
            loadingOutput = false
            if (chunk == null) {
                outputError = true
                text = "读取失败或输出已过期"
                shots = emptyList()
            } else {
                detail = chunk.task
                knownTasks[chunk.task.taskId] = chunk.task
                outputError = false
                availableFrom = chunk.availableFrom
                logTruncated = chunk.logTruncated
                logsExpired = chunk.logsExpired
                if (chunk.gap || cursor == null || cursor != chunk.from) {
                    loadedFrom = chunk.from
                    tail = chunk.text
                } else {
                    tail += chunk.text
                    if (tail.length > MAX_DISPLAY_LOG_CHARS) {
                        tail = tail.takeLast(MAX_DISPLAY_LOG_CHARS).dropWhile { it.isLowSurrogate() }
                    }
                }
                text = tail.ifBlank { chunk.result?.summary.orEmpty() }
                shots = chunk.gallery()
                cursor = chunk.resumeCursor
            }
            // Terminal tasks need one read. Don't poll a missing historical link forever.
            selected?.finishedAt != null || chunk?.task?.finishedAt != null ||
                (chunk == null && listed == null && detail == null)
        }
    }

    // Do not rely on a final output notification: the daemon releases the
    // foreground buffer before the tool result arrives in the transcript.
    LaunchedEffect(activeForegroundShell) {
        val req = activeForegroundShell ?: return@LaunchedEffect
        if (!req.running || req.completed) return@LaunchedEffect
        val finished = vm.uiState.mapNotNull { state ->
            if (state.activeTarget == target && state.activeSessionId == sid) req.completedFrom(state.events) else null
        }.first()
        if (activeForegroundShell == req) activeForegroundShell = finished
    }

    // Foreground inline shell streaming
    LaunchedEffect(visible, activeForegroundShell?.invocationId, activeForegroundShell?.callId, activeForegroundShell?.completed, fgStderr) {
        val req = activeForegroundShell ?: return@LaunchedEffect
        if (!req.running || req.completed) {
            fgStdoutBytes = req.stdout.toByteArray().size.toLong()
            fgStderrBytes = req.stderr.toByteArray().size.toLong()
            fgText = if (fgStderr) req.stderr else req.stdout
            fgLoadedFrom = 0L
            return@LaunchedEffect
        }
        if (!visible) return@LaunchedEffect
        fgStream = ShellStreamState.Loading
        val readStderr = fgStderr
        val signals = vm.inlineShellOutput.inlineShellSignals(sid, req.invocationId, req.callId, readStderr)
        signals.first {
            val read = runCatching {
                vm.readInlineShellOutput(
                    target = target,
                    sid = sid,
                    invocationId = req.invocationId,
                    callId = req.callId,
                    stderr = readStderr,
                    cursor = null,
                    limit = INITIAL_LOG_PAGE_BYTES,
                    alignLine = true,
                )
            }
            if (!isActive || activeForegroundShell != req || fgStderr != readStderr) return@first true
            fgStream = shellStreamState(read.exceptionOrNull())
            val res = read.getOrNull()
            if (res != null) {
                if (res.promoted && res.task != null) {
                    activeForegroundShell = null
                    selectedId = res.task.taskId
                    stderr = readStderr
                    sheetOpen = true
                    refreshNonce += 1
                    return@first true
                }
                fgText = res.text
                fgLoadedFrom = res.from
                if (readStderr) fgStderrBytes = maxOf(fgStderrBytes, res.totalBytes)
                else fgStdoutBytes = maxOf(fgStdoutBytes, res.totalBytes)
                val terminal = res.status in setOf("succeeded", "failed", "cancelled", "timed_out", "interrupted")
                if (terminal) return@first true
            }
            false
        }
    }

    // 输入框上方仅在有运行中任务时显示一行紧凑状态条，全部完成后自动收起。
    if (active.isNotEmpty()) {
        val bannerShape = RoundedCornerShape(12.dp)
        val preview = remember(active) {
            if (active.size == 1) compactTaskCommandPreview(active.first(), maxChars = 48) else ""
        }
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = PageHorizontalPadding, vertical = SpacingXs)
                .clip(bannerShape)
                .background(PrimaryContainer.copy(alpha = 0.38f))
                .border(1.dp, Primary.copy(alpha = 0.22f), bannerShape)
                .semantics { testTagsAsResourceId = true }
                .testTag("agent.asyncTasks.banner")
                .clickable {
                    selectedId = active.first().taskId
                    stderr = false
                    sheetOpen = true
                }
                .padding(horizontal = SpacingMd, vertical = 9.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(SpacingSm),
        ) {
            LoadingSpinner(
                modifier = Modifier.size(14.dp),
                color = Primary,
                strokeWidth = 1.8.dp,
            )
            Text(
                text = if (active.size == 1) "后台任务进行中" else "${active.size} 个后台任务进行中",
                style = MaterialTheme.typography.labelMedium.copy(fontWeight = FontWeight.SemiBold),
                color = Primary,
                maxLines = 1,
            )
            if (preview.isNotEmpty()) {
                Text(
                    text = preview,
                    style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                    color = TextMuted,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
            } else {
                Spacer(modifier = Modifier.weight(1f))
            }
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                Text(
                    text = "查看",
                    style = MaterialTheme.typography.labelSmall.copy(fontWeight = FontWeight.Medium),
                    color = Primary,
                )
                Icon(
                    imageVector = Icons.AutoMirrored.Filled.KeyboardArrowRight,
                    contentDescription = "查看后台任务",
                    tint = Primary,
                    modifier = Modifier.size(16.dp),
                )
            }
        }
    }

    if (sheetOpen) {
        val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
        var contentHeightPx by remember { mutableIntStateOf(0) }
        SyncExpandedBottomSheetOnHeightChange(
            sheetState = sheetState,
            contentHeightPx = contentHeightPx,
            onUnexpectedHidden = { sheetOpen = false },
        )
        ModalBottomSheet(
            onDismissRequest = { sheetOpen = false },
            sheetState = sheetState,
            containerColor = Card,
            dragHandle = { BottomSheetDefaults.DragHandle(color = Border) },
            contentWindowInsets = { WindowInsets(0, 0, 0, 0) },
        ) {
            Box(modifier = Modifier.fillMaxWidth().onSizeChanged { contentHeightPx = it.height }) {
                AsyncTaskDetailSheetContent(
                    rows = sheetRows,
                    activeCount = sheetRows.count { it.finishedAt == null },
                    selected = selected,
                    stderr = stderr,
                    outputText = text,
                    loadedFrom = loadedFrom,
                    availableFrom = availableFrom,
                    logTruncated = logTruncated,
                    logsExpired = logsExpired,
                    loadingEarlier = loadingEarlier,
                    loadingOutput = loadingOutput,
                    outputError = outputError,
                    shots = shots,
                    onSelectTask = { taskId ->
                        if (selectedId != taskId) {
                            selectedId = taskId
                            stderr = false
                        }
                    },
                    onSelectStream = { useStderr ->
                        if (stderr != useStderr) {
                            stderr = useStderr
                        }
                    },
                    onLoadEarlier = {
                        val id = selectedId
                        val before = loadedFrom
                        val readStderr = stderr
                        if (id.isNotBlank() && before > availableFrom && !loadingEarlier) {
                            loadingEarlier = true
                            scope.launch {
                                val earlier = runCatching {
                                    vm.readTaskTail(
                                        target = target,
                                        sid = sid,
                                        id = id,
                                        stderr = readStderr,
                                        before = before,
                                        limit = INITIAL_LOG_PAGE_BYTES,
                                        alignLine = true,
                                    )
                                }.getOrNull()
                                loadingEarlier = false
                                if (earlier != null && id == selectedId && readStderr == stderr) {
                                    availableFrom = earlier.availableFrom
                                    loadedFrom = earlier.from
                                    val prefix = earlier.text
                                    val separator = if (earlier.next < before) "\n…（中间存在日志缺口）…\n" else ""
                                    text = (prefix + separator + text).take(MAX_DISPLAY_LOG_CHARS * 2)
                                }
                            }
                        }
                    },
                    onShowShots = showShots,
                    onClose = { sheetOpen = false },
                )
            }
        }
    }

    activeForegroundShell?.let { fgReq ->
        val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
        var contentHeightPx by remember { mutableIntStateOf(0) }
        SyncExpandedBottomSheetOnHeightChange(
            sheetState = sheetState,
            contentHeightPx = contentHeightPx,
            onUnexpectedHidden = { activeForegroundShell = null },
        )
        ModalBottomSheet(
            onDismissRequest = { activeForegroundShell = null },
            sheetState = sheetState,
            containerColor = Card,
            dragHandle = { BottomSheetDefaults.DragHandle(color = Border) },
            contentWindowInsets = { WindowInsets(0, 0, 0, 0) },
        ) {
            Box(modifier = Modifier.fillMaxWidth().onSizeChanged { contentHeightPx = it.height }) {
                ForegroundShellSheetContent(
                    request = fgReq,
                    stderr = fgStderr,
                    stdoutBytes = fgStdoutBytes,
                    stderrBytes = fgStderrBytes,
                    outputText = fgText,
                    loadedFrom = fgLoadedFrom,
                    stream = fgStream,
                    onSelectStream = { useStderr ->
                        if (fgStderr != useStderr) {
                            fgStderr = useStderr
                            if (!fgReq.running || fgReq.completed) {
                                fgText = if (useStderr) fgReq.stderr else fgReq.stdout
                            }
                        }
                    },
                    onClose = { activeForegroundShell = null },
                )
            }
        }
    }
}

@OptIn(ExperimentalComposeUiApi::class)
@Composable
private fun AsyncTaskDetailSheetContent(
    rows: List<AsyncTaskView>,
    activeCount: Int,
    selected: AsyncTaskView?,
    stderr: Boolean,
    outputText: String,
    loadedFrom: Long,
    availableFrom: Long,
    logTruncated: Boolean,
    logsExpired: Boolean,
    loadingEarlier: Boolean,
    loadingOutput: Boolean,
    outputError: Boolean,
    shots: List<ViewerImage>,
    onSelectTask: (String) -> Unit,
    onSelectStream: (Boolean) -> Unit,
    onLoadEarlier: () -> Unit,
    onShowShots: (List<ViewerImage>) -> Unit,
    onClose: () -> Unit,
) {
    val isDark = LocalStockColors.current.isDark
    val clipboard = LocalClipboardManager.current
    var copied by remember(selected?.taskId, stderr) { mutableStateOf(false) }
    var copyTick by remember { mutableStateOf(0) }
    var nowMs by remember(selected?.taskId) { mutableLongStateOf(System.currentTimeMillis()) }
    LaunchedEffect(selected?.taskId, selected?.finishedAt) {
        if (selected != null && selected.finishedAt == null && selected.startedAt > 0L) {
            while (isActive) {
                nowMs = System.currentTimeMillis()
                delay(1_000)
            }
        }
    }
    LaunchedEffect(copyTick) {
        if (copyTick > 0) {
            delay(1_800)
            copied = false
        }
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .navigationBarsPadding()
            .padding(horizontal = PageHorizontalPadding)
            .padding(bottom = 16.dp)
            .semantics { testTagsAsResourceId = true }
            .testTag("agent.asyncTasks.sheet"),
        verticalArrangement = Arrangement.spacedBy(SpacingMd),
    ) {
        // 顶部标题栏
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(SpacingSm),
        ) {
            Box(
                modifier = Modifier
                    .size(30.dp)
                    .clip(RoundedCornerShape(SmallCornerRadius))
                    .background(PrimaryContainer),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = Icons.Default.Terminal,
                    contentDescription = null,
                    tint = Primary,
                    modifier = Modifier.size(17.dp),
                )
            }
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = "后台任务",
                    style = MaterialTheme.typography.titleMedium.copy(fontWeight = FontWeight.SemiBold),
                    color = TextPrimary,
                )
                Text(
                    text = when {
                        rows.isEmpty() -> "当前会话暂无后台任务"
                        activeCount > 0 -> "$activeCount 个运行中 · 共 ${rows.size} 条"
                        else -> "共 ${rows.size} 条（均已结束）"
                    },
                    style = MaterialTheme.typography.labelSmall,
                    color = TextSubtle,
                )
            }
            IconButton(
                onClick = onClose,
                modifier = Modifier.size(36.dp),
            ) {
                Icon(
                    imageVector = Icons.Default.Close,
                    contentDescription = "关闭后台任务",
                    tint = TextSubtle,
                    modifier = Modifier.size(20.dp),
                )
            }
        }

        if (selected == null) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(12.dp))
                    .background(CardVariant.copy(alpha = 0.5f))
                    .padding(vertical = 28.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = if (loadingOutput) "正在读取后台任务…" else "当前会话暂无可查看的后台任务",
                    style = MaterialTheme.typography.bodySmall,
                    color = TextSubtle,
                )
            }
            return@Column
        }

        // 多任务切换条
        if (rows.size > 1) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(SpacingSm),
            ) {
                rows.forEach { task ->
                    val isSelected = task.taskId == selected.taskId
                    val chipShape = RoundedCornerShape(10.dp)
                    val dotColor = taskStatusTint(task.status)
                    val title = compactTaskCommandPreview(task, maxChars = 22).ifBlank { "#${task.taskId.take(6)}" }
                    Row(
                        modifier = Modifier
                            .clip(chipShape)
                            .background(if (isSelected) PrimaryContainer.copy(alpha = 0.55f) else CardVariant.copy(alpha = 0.7f))
                            .border(
                                width = 1.dp,
                                color = if (isSelected) Primary.copy(alpha = 0.5f) else Border,
                                shape = chipShape,
                            )
                            .clickable { onSelectTask(task.taskId) }
                            .padding(horizontal = 10.dp, vertical = 7.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Box(
                            modifier = Modifier
                                .size(7.dp)
                                .clip(CircleShape)
                                .background(dotColor),
                        )
                        Text(
                            text = title,
                            style = MaterialTheme.typography.labelSmall.copy(
                                fontFamily = FontFamily.Monospace,
                                fontWeight = if (isSelected) FontWeight.SemiBold else FontWeight.Normal,
                            ),
                            color = if (isSelected) TextPrimary else TextMuted,
                            maxLines = 1,
                        )
                        Text(
                            text = statusLabelOf(task.status),
                            style = MaterialTheme.typography.labelSmall,
                            color = if (isSelected) Primary else TextSubtle,
                            maxLines = 1,
                        )
                    }
                }
            }
        }

        // 任务元信息与命令卡片
        val infoShape = RoundedCornerShape(12.dp)
        val elapsedText = formatTaskElapsed(selected, nowMs)
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .clip(infoShape)
                .background(CardVariant.copy(alpha = 0.55f))
                .border(1.dp, Border, infoShape)
                .padding(SpacingMd),
            verticalArrangement = Arrangement.spacedBy(SpacingSm),
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState()),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                TaskStatusBadge(status = selected.status, running = selected.finishedAt == null)
                Text(
                    text = "#${selected.taskId.take(6)}",
                    style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                    color = TextSubtle,
                    modifier = Modifier
                        .clip(RoundedCornerShape(6.dp))
                        .background(Card)
                        .border(1.dp, Border, RoundedCornerShape(6.dp))
                        .padding(horizontal = 6.dp, vertical = 2.dp),
                )
                selected.exitCode?.let { code ->
                    val ok = code == 0
                    Text(
                        text = "exit $code",
                        style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                        color = if (ok) Success else Danger,
                        modifier = Modifier
                            .clip(RoundedCornerShape(6.dp))
                            .background(if (ok) SuccessBg else DangerBg)
                            .padding(horizontal = 6.dp, vertical = 2.dp),
                    )
                }
                if (elapsedText.isNotEmpty()) {
                    Text(
                        text = "耗时 $elapsedText",
                        style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                        color = TextSubtle,
                    )
                }
                selected.timeoutSeconds?.takeIf { it > 0L }?.let { timeout ->
                    Text(
                        text = "超时 ${timeout}s",
                        style = MaterialTheme.typography.labelSmall,
                        color = TextSubtle,
                    )
                }
                if (selected.matches.isNotEmpty()) {
                    Text(
                        text = "命中 ${selected.matches.size}",
                        style = MaterialTheme.typography.labelSmall,
                        color = Primary,
                        modifier = Modifier
                            .clip(RoundedCornerShape(6.dp))
                            .background(PrimaryContainer.copy(alpha = 0.5f))
                            .padding(horizontal = 6.dp, vertical = 2.dp),
                    )
                }
            }

            val displayCmd = selected.command.trim().ifEmpty { selected.action.trim() }
            if (displayCmd.isNotEmpty()) {
                SelectionContainer {
                    Text(
                        text = if (selected.command.isNotBlank()) "$ $displayCmd" else displayCmd,
                        style = MaterialTheme.typography.bodySmall.copy(
                            fontFamily = FontFamily.Monospace,
                            lineHeight = 18.sp,
                        ),
                        color = TextPrimary,
                        maxLines = 4,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }

            if (selected.workingDirectory.isNotBlank()) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Icon(
                        imageVector = Icons.Default.FolderOpen,
                        contentDescription = null,
                        tint = TextSubtle,
                        modifier = Modifier.size(13.dp),
                    )
                    Text(
                        text = selected.workingDirectory,
                        style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                        color = TextSubtle,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }

            selected.usage?.let { usage ->
                Text(
                    text = "用量 ${usage.totalTokens} tokens · 输入 ${usage.inputTokens} / 输出 ${usage.outputTokens}",
                    style = MaterialTheme.typography.labelSmall,
                    color = TextSubtle,
                )
            }

            if (shots.isNotEmpty()) {
                Row(
                    modifier = Modifier
                        .clip(RoundedCornerShape(SmallCornerRadius))
                        .background(PrimaryContainer.copy(alpha = 0.5f))
                        .clickable { onShowShots(shots) }
                        .padding(horizontal = 10.dp, vertical = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Icon(
                        imageVector = Icons.Default.Image,
                        contentDescription = null,
                        tint = Primary,
                        modifier = Modifier.size(14.dp),
                    )
                    Text(
                        text = "查看截图（${shots.size}）",
                        style = MaterialTheme.typography.labelSmall.copy(fontWeight = FontWeight.Medium),
                        color = Primary,
                    )
                }
            }
        }

        // stdout / stderr 分段切换 + 复制输出
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Row(
                modifier = Modifier
                    .clip(RoundedCornerShape(10.dp))
                    .background(CardVariant)
                    .padding(3.dp),
                horizontalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                StreamSegmentTab(
                    label = "stdout",
                    bytes = selected.stdoutBytes,
                    selected = !stderr,
                    testTag = "agent.asyncTasks.stream.stdout",
                    onClick = { onSelectStream(false) },
                )
                StreamSegmentTab(
                    label = "stderr",
                    bytes = selected.stderrBytes,
                    selected = stderr,
                    highlightDot = selected.stderrBytes > 0 && !stderr,
                    testTag = "agent.asyncTasks.stream.stderr",
                    onClick = { onSelectStream(true) },
                )
            }

            val canCopy = outputText.isNotBlank() && !outputError && !loadingOutput
            Row(
                modifier = Modifier
                    .clip(RoundedCornerShape(SmallCornerRadius))
                    .clickable(enabled = canCopy) {
                        clipboard.setText(AnnotatedString(stripAnsi(outputText)))
                        copied = true
                        copyTick += 1
                    }
                    .padding(horizontal = 8.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Icon(
                    imageVector = if (copied) Icons.Default.Check else Icons.Default.ContentCopy,
                    contentDescription = "复制输出",
                    tint = when {
                        copied -> Success
                        canCopy -> TextMuted
                        else -> TextSubtle.copy(alpha = 0.45f)
                    },
                    modifier = Modifier.size(14.dp),
                )
                Text(
                    text = if (copied) "已复制" else "复制",
                    style = MaterialTheme.typography.labelSmall,
                    color = when {
                        copied -> Success
                        canCopy -> TextMuted
                        else -> TextSubtle.copy(alpha = 0.45f)
                    },
                )
            }
        }

        // 向前分页 / 日志截断提示条
        val canLoadEarlier = loadedFrom > availableFrom && !outputError
        val noticeText = when {
            canLoadEarlier -> "已省略前面 ${formatTaskByteCount(loadedFrom)}"
            logsExpired -> "磁盘日志已清理，当前仅展示内存保留的末尾输出"
            loadedFrom > 0L -> "更早内容（前 ${formatTaskByteCount(loadedFrom)}）未保留"
            logTruncated -> "磁盘日志不完整，仅展示可用部分"
            else -> null
        }
        if (noticeText != null) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .background(CardVariant.copy(alpha = 0.7f))
                    .padding(horizontal = 10.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Text(
                    text = noticeText,
                    style = MaterialTheme.typography.labelSmall,
                    color = TextMuted,
                    modifier = Modifier.weight(1f),
                )
                if (canLoadEarlier) {
                    Row(
                        modifier = Modifier
                            .clip(RoundedCornerShape(6.dp))
                            .background(PrimaryContainer.copy(alpha = 0.6f))
                            .clickable(enabled = !loadingEarlier, onClick = onLoadEarlier)
                            .padding(horizontal = 8.dp, vertical = 3.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        if (loadingEarlier) {
                            LoadingSpinner(modifier = Modifier.size(10.dp), color = Primary, strokeWidth = 1.4.dp)
                        } else {
                            Icon(Icons.Default.History, contentDescription = null, tint = Primary, modifier = Modifier.size(12.dp))
                        }
                        Text(
                            text = if (loadingEarlier) "加载中…" else "加载更早日志",
                            style = MaterialTheme.typography.labelSmall.copy(fontWeight = FontWeight.Medium),
                            color = Primary,
                        )
                    }
                }
            }
        }

        // 终端输出区域（支持 ANSI 色彩 + 智能跟随滚动）
        TerminalOutputBox(
            outputText = outputText,
            loadingOutput = loadingOutput,
            outputError = outputError,
            stderr = stderr,
            isDark = isDark,
            autoFollowKey = "${selected.taskId}:$stderr",
            active = selected.finishedAt == null,
            testTag = "agent.asyncTasks.output",
        )
    }
}

@OptIn(ExperimentalComposeUiApi::class)
@Composable
private fun ForegroundShellSheetContent(
    request: ForegroundShellRequest,
    stderr: Boolean,
    stdoutBytes: Long,
    stderrBytes: Long,
    outputText: String,
    loadedFrom: Long,
    stream: ShellStreamState,
    onSelectStream: (Boolean) -> Unit,
    onClose: () -> Unit,
) {
    val pending = request.running && !request.completed
    val loadingOutput = pending && stream == ShellStreamState.Loading
    val isDark = LocalStockColors.current.isDark
    val clipboard = LocalClipboardManager.current
    var copied by remember(request.callId, stderr) { mutableStateOf(false) }
    var copyTick by remember { mutableStateOf(0) }
    LaunchedEffect(copyTick) {
        if (copyTick > 0) {
            delay(1_800)
            copied = false
        }
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .navigationBarsPadding()
            .padding(horizontal = PageHorizontalPadding)
            .padding(bottom = 16.dp)
            .semantics { testTagsAsResourceId = true }
            .testTag("agent.foregroundShell.sheet"),
        verticalArrangement = Arrangement.spacedBy(SpacingMd),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(SpacingSm),
        ) {
            Box(
                modifier = Modifier
                    .size(30.dp)
                    .clip(RoundedCornerShape(SmallCornerRadius))
                    .background(PrimaryContainer),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = Icons.Default.Terminal,
                    contentDescription = null,
                    tint = Primary,
                    modifier = Modifier.size(17.dp),
                )
            }
            Column(modifier = Modifier.weight(1f)) {
                Text(
                    text = "终端命令",
                    style = MaterialTheme.typography.titleMedium.copy(fontWeight = FontWeight.SemiBold),
                    color = TextPrimary,
                )
                Text(
                    text = when {
                        pending -> stream.hint
                        request.timedOut -> "命令执行超时"
                        request.exitCode != null -> "已结束 · exit ${request.exitCode}"
                        else -> "已结束"
                    },
                    style = MaterialTheme.typography.labelSmall,
                    color = TextSubtle,
                )
            }
            IconButton(
                onClick = onClose,
                modifier = Modifier.size(36.dp),
            ) {
                Icon(
                    imageVector = Icons.Default.Close,
                    contentDescription = "关闭终端命令",
                    tint = TextSubtle,
                    modifier = Modifier.size(20.dp),
                )
            }
        }

        val infoShape = RoundedCornerShape(12.dp)
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .clip(infoShape)
                .background(CardVariant.copy(alpha = 0.55f))
                .border(1.dp, Border, infoShape)
                .padding(SpacingMd),
            verticalArrangement = Arrangement.spacedBy(SpacingSm),
        ) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                val status = when {
                    pending -> "running"
                    request.timedOut -> "timed_out"
                    request.exitCode != null && request.exitCode != 0 -> "failed"
                    else -> "succeeded"
                }
                TaskStatusBadge(status = status, running = pending, label = if (pending) stream.label else statusLabelOf(status))
                request.exitCode?.let { code ->
                    val ok = code == 0
                    Text(
                        text = "exit $code",
                        style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                        color = if (ok) Success else Danger,
                        modifier = Modifier
                            .clip(RoundedCornerShape(6.dp))
                            .background(if (ok) SuccessBg else DangerBg)
                            .padding(horizontal = 6.dp, vertical = 2.dp),
                    )
                }
            }
            if (request.command.isNotBlank()) {
                SelectionContainer {
                    Text(
                        text = "$ ${request.command}",
                        style = MaterialTheme.typography.bodySmall.copy(
                            fontFamily = FontFamily.Monospace,
                            lineHeight = 18.sp,
                        ),
                        color = TextPrimary,
                        maxLines = 5,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
            if (request.workingDirectory.isNotBlank()) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Icon(Icons.Default.FolderOpen, contentDescription = null, tint = TextSubtle, modifier = Modifier.size(13.dp))
                    Text(
                        text = request.workingDirectory,
                        style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                        color = TextSubtle,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Row(
                modifier = Modifier
                    .clip(RoundedCornerShape(10.dp))
                    .background(CardVariant)
                    .padding(3.dp),
                horizontalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                StreamSegmentTab(
                    label = "stdout",
                    bytes = stdoutBytes,
                    selected = !stderr,
                    testTag = "agent.foregroundShell.stream.stdout",
                    onClick = { onSelectStream(false) },
                )
                StreamSegmentTab(
                    label = "stderr",
                    bytes = stderrBytes,
                    selected = stderr,
                    highlightDot = stderrBytes > 0 && !stderr,
                    testTag = "agent.foregroundShell.stream.stderr",
                    onClick = { onSelectStream(true) },
                )
            }
            val canCopy = outputText.isNotBlank() && !loadingOutput
            Row(
                modifier = Modifier
                    .clip(RoundedCornerShape(SmallCornerRadius))
                    .clickable(enabled = canCopy) {
                        clipboard.setText(AnnotatedString(stripAnsi(outputText)))
                        copied = true
                        copyTick += 1
                    }
                    .padding(horizontal = 8.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Icon(
                    imageVector = if (copied) Icons.Default.Check else Icons.Default.ContentCopy,
                    contentDescription = "复制输出",
                    tint = if (copied) Success else if (canCopy) TextMuted else TextSubtle.copy(alpha = 0.45f),
                    modifier = Modifier.size(14.dp),
                )
                Text(
                    text = if (copied) "已复制" else "复制",
                    style = MaterialTheme.typography.labelSmall,
                    color = if (copied) Success else if (canCopy) TextMuted else TextSubtle.copy(alpha = 0.45f),
                )
            }
        }

        if (loadedFrom > 0L) {
            Text(
                text = "前台实时缓冲已省略前面 ${formatTaskByteCount(loadedFrom)}（仅保留末尾 64K）",
                style = MaterialTheme.typography.labelSmall,
                color = TextSubtle,
            )
        }

        TerminalOutputBox(
            outputText = outputText,
            loadingOutput = loadingOutput,
            outputError = false,
            stderr = stderr,
            isDark = isDark,
            autoFollowKey = "fg:${request.callId}:$stderr",
            active = request.running && !request.completed,
            testTag = "agent.foregroundShell.output",
        )
    }
}

@OptIn(ExperimentalComposeUiApi::class)
@Composable
private fun TerminalOutputBox(
    outputText: String,
    loadingOutput: Boolean,
    outputError: Boolean,
    stderr: Boolean,
    isDark: Boolean,
    autoFollowKey: String,
    active: Boolean,
    testTag: String,
) {
    val scope = rememberCoroutineScope()
    val listState = rememberLazyListState()
    var autoFollow by remember(autoFollowKey) { mutableStateOf(true) }
    val atBottom = !listState.canScrollForward

    val chunker = remember(autoFollowKey) {
        IncrementalAnsiLogChunker(linesPerChunk = 36, isDark = true, defaultColor = TerminalTextPrimary)
    }
    val chunks = remember(chunker, outputText, outputError) {
        if (outputError || outputText.isBlank()) {
            emptyList()
        } else {
            chunker.update(outputText)
        }
    }

    LaunchedEffect(listState.isScrollInProgress, atBottom) {
        if (listState.isScrollInProgress) {
            autoFollow = atBottom
        }
    }
    LaunchedEffect(chunks.size, outputText.length, autoFollowKey) {
        if (autoFollow && chunks.isNotEmpty()) {
            listState.scrollToItem(chunks.lastIndex, scrollOffset = Int.MAX_VALUE / 2)
        }
    }

    val terminalBg = if (isDark) TerminalSurfaceDark else TerminalSurfaceLight
    val terminalShape = RoundedCornerShape(12.dp)
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 140.dp, max = 360.dp)
            .clip(terminalShape)
            .background(terminalBg)
            .border(1.dp, if (isDark) Border else Color.Transparent, terminalShape)
            .semantics { testTagsAsResourceId = true }
            .testTag(testTag),
    ) {
        when {
            loadingOutput && outputText.isEmpty() -> {
                Row(
                    modifier = Modifier.padding(SpacingMd),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(SpacingSm),
                ) {
                    LoadingSpinner(
                        modifier = Modifier.size(13.dp),
                        color = TerminalTextMuted,
                        strokeWidth = 1.6.dp,
                    )
                    Text(
                        text = "正在读取输出…",
                        style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
                        color = TerminalTextMuted,
                    )
                }
            }
            outputText.isBlank() -> {
                Text(
                    text = if (stderr) "暂无 stderr 输出" else "暂无 stdout 输出",
                    style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
                    color = TerminalTextMuted,
                    modifier = Modifier.padding(SpacingMd),
                )
            }
            outputError -> {
                SelectionContainer {
                    Text(
                        text = outputText,
                        style = MaterialTheme.typography.bodySmall.copy(
                            fontFamily = FontFamily.Monospace,
                            fontSize = 12.sp,
                            lineHeight = 18.sp,
                        ),
                        color = Danger,
                        modifier = Modifier.padding(SpacingMd),
                    )
                }
            }
            else -> {
                SelectionContainer {
                    LazyColumn(
                        state = listState,
                        modifier = Modifier.fillMaxWidth(),
                        contentPadding = PaddingValues(SpacingMd),
                    ) {
                        items(chunks, key = { it.id }) { chunk ->
                            Text(
                                text = chunk.text,
                                style = MaterialTheme.typography.bodySmall.copy(
                                    fontFamily = FontFamily.Monospace,
                                    fontSize = 12.sp,
                                    lineHeight = 18.sp,
                                ),
                                color = TerminalTextPrimary,
                                modifier = Modifier.fillMaxWidth(),
                            )
                        }
                    }
                }
            }
        }
        if (active && !autoFollow && !atBottom && chunks.isNotEmpty()) {
            Row(
                modifier = Modifier
                    .align(Alignment.BottomEnd)
                    .padding(10.dp)
                    .clip(RoundedCornerShape(999.dp))
                    .background(Primary)
                    .clickable {
                        autoFollow = true
                        scope.launch { listState.animateScrollToItem(chunks.lastIndex) }
                    }
                    .padding(horizontal = 10.dp, vertical = 5.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Icon(Icons.Default.ArrowDownward, contentDescription = null, tint = Color.White, modifier = Modifier.size(12.dp))
                Text("回到底部", style = MaterialTheme.typography.labelSmall, color = Color.White)
            }
        }
    }
}

@OptIn(ExperimentalComposeUiApi::class)
@Composable
private fun StreamSegmentTab(
    label: String,
    bytes: Long,
    selected: Boolean,
    highlightDot: Boolean = false,
    testTag: String,
    onClick: () -> Unit,
) {
    val sizeText = formatTaskByteCount(bytes)
    val shape = RoundedCornerShape(8.dp)
    Row(
        modifier = Modifier
            .clip(shape)
            .background(if (selected) Card else Color.Transparent)
            .then(if (selected) Modifier.border(0.5.dp, Border, shape) else Modifier)
            .semantics { testTagsAsResourceId = true }
            .testTag(testTag)
            .clickable(onClick = onClick)
            .padding(horizontal = 12.dp, vertical = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(5.dp),
    ) {
        if (highlightDot) {
            Box(
                modifier = Modifier
                    .size(6.dp)
                    .clip(CircleShape)
                    .background(Danger),
            )
        }
        Text(
            text = label,
            style = MaterialTheme.typography.labelSmall.copy(
                fontFamily = FontFamily.Monospace,
                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
            ),
            color = if (selected) TextPrimary else TextMuted,
        )
        if (sizeText.isNotEmpty()) {
            Text(
                text = sizeText,
                style = MaterialTheme.typography.labelSmall.copy(fontSize = 10.sp),
                color = TextSubtle,
            )
        }
    }
}

@Composable
private fun TaskStatusBadge(status: String, running: Boolean, label: String = statusLabelOf(status)) {
    val (fg, bg) = when (status) {
        "running", "queued", "reserved" -> Primary to PrimaryContainer.copy(alpha = 0.7f)
        "succeeded" -> Success to SuccessBg
        "failed", "timed_out" -> Danger to DangerBg
        "cancelling", "partial", "interrupted" -> TerminalWarningColor to TerminalWarningColor.copy(alpha = 0.14f)
        else -> TextMuted to Card
    }
    Row(
        modifier = Modifier
            .clip(RoundedCornerShape(999.dp))
            .background(bg)
            .padding(horizontal = 8.dp, vertical = 3.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(5.dp),
    ) {
        if (running) {
            LoadingSpinner(
                modifier = Modifier.size(10.dp),
                color = fg,
                strokeWidth = 1.4.dp,
            )
        } else {
            Box(
                modifier = Modifier
                    .size(6.dp)
                    .clip(CircleShape)
                    .background(fg),
            )
        }
        Text(
            text = label,
            style = MaterialTheme.typography.labelSmall.copy(fontWeight = FontWeight.Medium),
            color = fg,
        )
    }
}

@Composable
private fun taskStatusTint(status: String): Color = when (status) {
    "running", "queued", "reserved" -> Primary
    "succeeded" -> Success
    "failed", "timed_out" -> Danger
    "cancelling", "partial", "interrupted" -> TerminalWarningColor
    else -> TextSubtle
}
