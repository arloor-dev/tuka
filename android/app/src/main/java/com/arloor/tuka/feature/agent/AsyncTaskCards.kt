package com.arloor.tuka.feature.agent

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleStartEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.arloor.tuka.core.agent.AsyncTaskView
import com.arloor.tuka.core.agent.AsyncTaskTail
import com.arloor.tuka.core.agent.TukaTarget
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.channelFlow
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

internal val LocalTaskLabels = compositionLocalOf<Map<String, String>> { emptyMap() }

private val statuses = mapOf(
    "queued" to "排队中", "reserved" to "已提交", "running" to "后台运行", "cancelling" to "正在停止",
    "cancelled" to "已取消", "partial" to "部分完成", "succeeded" to "已完成", "failed" to "失败",
    "timed_out" to "已超时", "interrupted" to "已中断，结果未知",
)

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

private val shotName = Regex("[a-f0-9-]{36}\\.(png|jpe?g|webp|gif)")

internal fun AsyncTaskTail.gallery(): List<ViewerImage> {
    val prefix = "/__tuka_async__/${task.sessionId}/${task.taskId}/"
    return result?.screenshots.orEmpty().filter {
        it.startsWith(prefix) && shotName.matches(it.removePrefix(prefix))
    }.takeLast(32).mapIndexed { index, path -> ViewerImage(path, "后台任务截图 ${index + 1}") }
}

@Composable
internal fun AsyncTaskCards(vm: AgentViewModel, target: TukaTarget, sid: String, labels: MutableMap<String, String>, showShots: (List<ViewerImage>) -> Unit) {
    var rows by remember { mutableStateOf(emptyList<AsyncTaskView>()) }
    var open by remember { mutableStateOf("") }
    var more by remember { mutableStateOf(false) }
    var stderr by remember { mutableStateOf(false) }
    var shots by remember { mutableStateOf(emptyList<ViewerImage>()) }
    var text by remember { mutableStateOf("") }
    var error by remember { mutableStateOf("") }
    var visible by remember { mutableStateOf(false) }
    val scope = rememberCoroutineScope()
    val updates by vm.asyncUpdates.collectAsStateWithLifecycle()
    LifecycleStartEffect(Unit) {
        visible = true
        onStopOrDispose { visible = false }
    }
    LaunchedEffect(visible, updates) {
        while (visible && isActive) {
            val result = runCatching { vm.readTasks(target, sid) }.getOrNull()
            if (result != null && isActive) {
                rows = result.filter { it.sessionId == sid && it.tool == "shell" }.map { task ->
                    val old = rows.find { it.taskId == task.taskId }
                    if (old != null && (old.revision > task.revision || (old.finishedAt != null && task.finishedAt == null))) old else task
                }
                labels.keys.retainAll(rows.map { it.taskId }.toSet())
                for (row in rows) labels[row.taskId] = statuses[row.status] ?: row.status
            }
            delay(15_000)
        }
    }
    val selected = rows.find { it.taskId == open }
    val showing = selected != null && (more || selected.finishedAt == null)
    LaunchedEffect(visible, open, stderr, selected?.finishedAt, showing) {
        text = ""
        shots = emptyList()
        if (!visible || !showing) return@LaunchedEffect
        val id = selected.taskId
        val readStderr = stderr
        var cursor: Long? = null
        var tail = ""
        val signals = if (selected.finishedAt != null) kotlinx.coroutines.flow.flowOf(Unit)
            else vm.asyncOutput.tailSignals(sid, id, readStderr)
        signals.collect {
            val chunk = runCatching {
                val data = vm.readTaskTail(target, sid, id, readStderr, cursor)
                check(data.task.taskId == id && data.task.sessionId == sid)
                // A burst may have produced a single SSE frame. Catch up once
                // instead of waiting for another frame that might never arrive.
                if (cursor != null && data.next < data.totalBytes && data.next > data.from) {
                    vm.readTaskTail(target, sid, id, readStderr, data.resumeCursor)
                        .let { last ->
                            if (last.from == data.next && !last.gap) last.copy(from = data.from, gap = data.gap, text = data.text + last.text)
                            else last
                        }
                } else data
            }.getOrNull()
            if (!isActive || id != open || stderr != readStderr) return@collect
            if (chunk == null) {
                text = "读取失败或输出已过期"
                shots = emptyList()
            } else if (chunk.task.taskId == id && chunk.task.sessionId == sid) {
                if (chunk.gap || cursor != chunk.from) tail = if (chunk.from > 0) "…\n" else ""
                tail = (tail + chunk.text).takeLast(8192).dropWhile { it.isLowSurrogate() }
                text = tail.ifBlank { chunk.result?.summary ?: "暂无输出" }
                shots = chunk.gallery()
                cursor = chunk.resumeCursor
            }
        }
    }
    if (rows.isEmpty()) return
    val active = rows.filter { it.finishedAt == null }
    Column(Modifier.fillMaxWidth().heightIn(max = 200.dp).verticalScroll(rememberScrollState()).padding(horizontal = 12.dp)) {
        Text("后台任务 · ${active.size} 进行中 / ${rows.size} 条 ${if (more) "▴" else "▾"}",
            Modifier.clickable { more = !more }.padding(vertical = 6.dp), style = MaterialTheme.typography.labelMedium)
        if (error.isNotEmpty()) Text(error, color = MaterialTheme.colorScheme.error)
        for (task in if (more) rows else active) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                val matches = if (task.matches.isEmpty()) "" else " · 命中 ${task.matches.size}"
                Text("${task.tool} · ${task.taskId.take(6)} · ${statuses[task.status] ?: task.status}$matches ${task.action}",
                    Modifier.weight(1f).clickable { open = if (open == task.taskId) "" else task.taskId; stderr = false }.padding(vertical = 8.dp),
                    style = MaterialTheme.typography.bodySmall, maxLines = 2)
                if (task.finishedAt == null) TextButton(
                    modifier = Modifier.testTag("stop-task-${task.taskId}"), enabled = task.status != "cancelling",
                    onClick = { scope.launch {
                        error = ""
                        runCatching { vm.stopTask(target, sid, task.taskId) }.onFailure { error = "停止失败，请重试" }
                    } },
                ) { Text("停止") }
            }
            if (task.taskId == open) {
                if (task.tool == "shell") TextButton(onClick = { stderr = !stderr }) { Text(if (stderr) "查看 stdout" else "查看 stderr") }
                task.usage?.let { Text("用量 ${it.totalTokens} tokens · 输入 ${it.inputTokens} / 输出 ${it.outputTokens}", style = MaterialTheme.typography.bodySmall) }
                if (shots.isNotEmpty()) TextButton(onClick = { showShots(shots) }) { Text("查看截图（${shots.size}）") }
                Text(text, style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace)
            }
        }
    }
}
