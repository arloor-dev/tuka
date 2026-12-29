package com.arloor.tuka.feature.agent

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Code
import androidx.compose.material.icons.filled.Computer
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.ErrorOutline
import androidx.compose.material.icons.filled.FolderOpen
import androidx.compose.material.icons.filled.Language
import androidx.compose.material.icons.filled.Schedule
import androidx.compose.material.icons.filled.Terminal
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.arloor.tuka.core.agent.AgentEvent
import com.arloor.tuka.core.agent.AsyncTaskView
import com.arloor.tuka.ui.Border
import com.arloor.tuka.ui.Card
import com.arloor.tuka.ui.CardVariant
import com.arloor.tuka.ui.Danger
import com.arloor.tuka.ui.DangerBg
import com.arloor.tuka.ui.LocalStockColors
import com.arloor.tuka.ui.Primary
import com.arloor.tuka.ui.PrimaryContainer
import com.arloor.tuka.ui.SmallCornerRadius
import com.arloor.tuka.ui.SpacingSm
import com.arloor.tuka.ui.SpacingXs
import com.arloor.tuka.ui.Success
import com.arloor.tuka.ui.SuccessBg
import com.arloor.tuka.ui.TextMuted
import com.arloor.tuka.ui.TextPrimary
import com.arloor.tuka.ui.TextSubtle
import kotlinx.coroutines.delay
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.longOrNull
import java.util.Locale

private val ToolWarningColor = Color(0xFFD97706)
private val DiffAddedBgLight = Color(0x1F16A34A)
private val DiffAddedBgDark = Color(0x2E22C55E)
private val DiffRemovedBgLight = Color(0x1FDC2626)
private val DiffRemovedBgDark = Color(0x2EEF4444)
private val DiffAddedFgLight = Color(0xFF15803D)
private val DiffAddedFgDark = Color(0xFF86EFAC)
private val DiffRemovedFgLight = Color(0xFFB91C1C)
private val DiffRemovedFgDark = Color(0xFFFCA5A5)
private val ShellInlineSurfaceLight = Color(0xFF141821)
private val ShellInlineSurfaceDark = Color(0xFF0B0E14)
private val ShellInlineTextPrimary = Color(0xFFE6EAF2)

internal data class ForegroundShellRequest(
    val invocationId: String,
    val callId: String,
    val command: String,
    val workingDirectory: String,
    val completed: Boolean,
    val running: Boolean,
    val exitCode: Int?,
    val timedOut: Boolean,
    val stdout: String,
    val stderr: String,
) {
    // The live buffer disappears on exit. A fast command may only ever be
    // observable through its committed result, even while the sheet is open.
    fun completedFrom(events: List<AgentEvent>): ForegroundShellRequest? {
        for (event in events.asReversed()) {
            if (event.invocationId != invocationId) continue
            for (part in event.parts.asReversed()) {
                if (part.callId != callId || part.name != "shell") continue
                if (part.isToolCall) return null
                if (!part.isToolResult) continue
                val result = part.result as? JsonObject ?: continue
                if (backgroundTaskId(result) != null) return null
                return copy(
                    running = false,
                    completed = true,
                    exitCode = result.intVal("exit_code"),
                    timedOut = result.boolVal("timed_out") == true,
                    stdout = result.rawStr("stdout"),
                    stderr = result.rawStr("stderr").ifEmpty { result.rawStr("error") },
                )
            }
        }
        return null
    }
}

internal val LocalOpenForegroundShell = compositionLocalOf<((ForegroundShellRequest) -> Unit)?> { null }
internal val LocalKnownTasksById = compositionLocalOf<Map<String, AsyncTaskView>> { emptyMap() }
internal val LocalOpenSubagentByTaskId = compositionLocalOf<((String) -> Unit)?> { null }

internal enum class DiffLineKind { Context, Added, Removed, Header }

internal data class SimpleDiffLine(
    val kind: DiffLineKind,
    val text: String,
)

internal data class PatchFileSummary(
    val op: String, // "编辑" | "新建" | "删除" | "移动"
    val path: String,
    val moveTo: String? = null,
    val lines: List<SimpleDiffLine>,
    val added: Int,
    val removed: Int,
) {
    val displayPath: String get() = if (!moveTo.isNullOrBlank()) "$path → $moveTo" else path
}

internal data class AwaitTaskRowView(
    val taskId: String,
    val tool: String,
    val title: String,
    val summary: String,
    val status: String,
    val exitCode: Int?,
    val metaLine: String,
    val isShell: Boolean,
    val isSubagent: Boolean,
)

internal fun formatElapsedMs(ms: Long): String {
    if (ms < 0L) return ""
    return when {
        ms < 1_000L -> "${ms}ms"
        ms < 60_000L -> String.format(Locale.US, "%.1fs", ms / 1000.0)
        else -> {
            val totalSecs = ms / 1_000L
            val mins = totalSecs / 60L
            val secs = totalSecs % 60L
            "${mins}m ${secs}s"
        }
    }
}

private fun JsonObject.str(key: String): String =
    (this[key] as? JsonPrimitive)?.contentOrNull?.trim().orEmpty()

private fun JsonObject.rawStr(key: String): String =
    (this[key] as? JsonPrimitive)?.contentOrNull.orEmpty()

private fun JsonObject.intVal(key: String): Int? =
    (this[key] as? JsonPrimitive)?.intOrNull

private fun JsonObject.longVal(key: String): Long? =
    (this[key] as? JsonPrimitive)?.longOrNull

private fun JsonObject.boolVal(key: String): Boolean? =
    (this[key] as? JsonPrimitive)?.booleanOrNull

/** 折叠行用的 O(N) 零 DP 分配轻量补丁预览，避免滚动时构建 Diff 列表。 */
internal fun quickApplyPatchPreview(patch: String): String {
    if (patch.isBlank()) return ""
    var firstPath = ""
    var fileCount = 0
    var added = 0
    var removed = 0
    var inFile = false
    var pos = 0
    val len = patch.length
    while (pos < len) {
        val nl = patch.indexOf('\n', pos).let { if (it < 0) len else it }
        val lineEnd = if (nl > pos && patch[nl - 1] == '\r') nl - 1 else nl
        val lineLen = lineEnd - pos
        when {
            patch.regionMatches(pos, "*** Update File:", 0, 16) -> {
                inFile = true
                fileCount++
                if (firstPath.isEmpty()) firstPath = patch.substring(pos + 16, lineEnd).trim()
            }
            patch.regionMatches(pos, "*** Add File:", 0, 13) -> {
                inFile = true
                fileCount++
                if (firstPath.isEmpty()) firstPath = patch.substring(pos + 13, lineEnd).trim()
            }
            patch.regionMatches(pos, "*** Delete File:", 0, 16) -> {
                inFile = true
                fileCount++
                if (firstPath.isEmpty()) firstPath = patch.substring(pos + 16, lineEnd).trim()
            }
            patch.regionMatches(pos, "*** End Patch", 0, 13) -> inFile = false
            inFile && lineLen > 0 -> {
                val c = patch[pos]
                if (c == '+' && !patch.regionMatches(pos, "+++", 0, 3)) added++
                else if (c == '-' && !patch.regionMatches(pos, "---", 0, 3)) removed++
            }
        }
        pos = nl + 1
    }
    if (firstPath.isEmpty()) return ""
    val fileName = firstPath.substringAfterLast('/').substringAfterLast('\\')
    val diffTag = buildString {
        if (added > 0) append("+$added")
        if (removed > 0) {
            if (isNotEmpty()) append(" ")
            append("-$removed")
        }
    }
    return buildString {
        append(fileName)
        if (fileCount > 1) append(" 等 $fileCount 个文件")
        if (diffTag.isNotEmpty()) append(" ($diffTag)")
    }
}

/** 折叠行用的轻量 Edit 预览：零 DP 分配，仅按首尾相同行跳过估算增删行数。 */
internal fun quickEditPreview(path: String, oldText: String, newText: String): String {
    if (path.isEmpty()) return ""
    val base = path.substringAfterLast('/').substringAfterLast('\\')
    if (oldText == newText) return base
    fun lineCount(s: String): Int {
        if (s.isEmpty()) return 0
        var count = 1
        for (i in s.indices) if (s[i] == '\n') count++
        return count
    }
    // 跳过共同前缀/后缀中的整行数，O(min(|old|, |new|)) 零集合分配
    var preChars = 0
    val minLen = minOf(oldText.length, newText.length)
    var commonPrefixLines = 0
    while (preChars < minLen && oldText[preChars] == newText[preChars]) {
        if (oldText[preChars] == '\n') commonPrefixLines++
        preChars++
    }
    var sufChars = 0
    val maxSuf = minLen - preChars
    var commonSuffixLines = 0
    while (sufChars < maxSuf && oldText[oldText.length - 1 - sufChars] == newText[newText.length - 1 - sufChars]) {
        if (oldText[oldText.length - 1 - sufChars] == '\n') commonSuffixLines++
        sufChars++
    }
    val shared = commonPrefixLines + commonSuffixLines
    val removed = (lineCount(oldText) - shared).coerceAtLeast(0)
    val added = (lineCount(newText) - shared).coerceAtLeast(0)
    val diffTag = buildString {
        if (added > 0) append("+$added")
        if (removed > 0) {
            if (isNotEmpty()) append(" ")
            append("-$removed")
        }
    }
    return if (diffTag.isNotEmpty()) "$base ($diffTag)" else base
}

/** 紧凑行级 Diff（Edit 工具 old_string -> new_string 对比）。 */
internal fun computeSimpleLineDiff(oldText: String, newText: String, maxLines: Int = 60): Triple<List<SimpleDiffLine>, Int, Int> {
    val oldLines = if (oldText.isEmpty()) emptyList() else oldText.replace("\r\n", "\n").split('\n')
    val newLines = if (newText.isEmpty()) emptyList() else newText.replace("\r\n", "\n").split('\n')
    var prefix = 0
    val minLen = minOf(oldLines.size, newLines.size)
    while (prefix < minLen && oldLines[prefix] == newLines[prefix]) prefix++
    var suffix = 0
    while (suffix < minLen - prefix &&
        oldLines[oldLines.size - 1 - suffix] == newLines[newLines.size - 1 - suffix]
    ) {
        suffix++
    }
    val oldMid = oldLines.subList(prefix, oldLines.size - suffix)
    val newMid = newLines.subList(prefix, newLines.size - suffix)
    val added = newMid.size
    val removed = oldMid.size
    val out = mutableListOf<SimpleDiffLine>()
    // 保留变更前最多 2 行上下文
    val leadStart = maxOf(0, prefix - 2)
    for (i in leadStart until prefix) {
        out += SimpleDiffLine(DiffLineKind.Context, "  ${oldLines[i]}")
    }
    // 对小段变更尝试 LCS 交错展示，过大则退化为块对比避免 O(N*M) 卡顿
    if (oldMid.size * newMid.size <= 4_000 && oldMid.isNotEmpty() && newMid.isNotEmpty()) {
        val n = oldMid.size
        val m = newMid.size
        val dp = Array(n + 1) { IntArray(m + 1) }
        for (i in n - 1 downTo 0) {
            for (j in m - 1 downTo 0) {
                dp[i][j] = if (oldMid[i] == newMid[j]) dp[i + 1][j + 1] + 1
                else maxOf(dp[i + 1][j], dp[i][j + 1])
            }
        }
        var i = 0
        var j = 0
        while (i < n && j < m) {
            when {
                oldMid[i] == newMid[j] -> {
                    out += SimpleDiffLine(DiffLineKind.Context, "  ${oldMid[i]}")
                    i++; j++
                }
                dp[i + 1][j] >= dp[i][j + 1] -> {
                    out += SimpleDiffLine(DiffLineKind.Removed, "- ${oldMid[i]}")
                    i++
                }
                else -> {
                    out += SimpleDiffLine(DiffLineKind.Added, "+ ${newMid[j]}")
                    j++
                }
            }
        }
        while (i < n) {
            out += SimpleDiffLine(DiffLineKind.Removed, "- ${oldMid[i++]}")
        }
        while (j < m) {
            out += SimpleDiffLine(DiffLineKind.Added, "+ ${newMid[j++]}")
        }
    } else {
        oldMid.forEach { out += SimpleDiffLine(DiffLineKind.Removed, "- $it") }
        newMid.forEach { out += SimpleDiffLine(DiffLineKind.Added, "+ $it") }
    }
    val trailEnd = minOf(oldLines.size, oldLines.size - suffix + 2)
    for (i in (oldLines.size - suffix) until trailEnd) {
        out += SimpleDiffLine(DiffLineKind.Context, "  ${oldLines[i]}")
    }
    val realAdded = out.count { it.kind == DiffLineKind.Added }.takeIf { it > 0 || added == 0 } ?: added
    val realRemoved = out.count { it.kind == DiffLineKind.Removed }.takeIf { it > 0 || removed == 0 } ?: removed
    val bounded = if (out.size > maxLines) out.take(maxLines) + SimpleDiffLine(DiffLineKind.Header, "… 已省略 ${out.size - maxLines} 行") else out
    return Triple(bounded, realAdded, realRemoved)
}

/** 解析 apply_patch 工具的补丁文本为按文件分组的 Diff 摘要。 */
internal fun parseApplyPatchFiles(patch: String, maxLinesPerFile: Int = 60): List<PatchFileSummary> {
    if (patch.isBlank()) return emptyList()
    val files = mutableListOf<PatchFileSummary>()
    var curOp: String? = null
    var curPath = ""
    var curMoveTo: String? = null
    val curLines = mutableListOf<SimpleDiffLine>()
    var curAdded = 0
    var curRemoved = 0

    fun flush() {
        val op = curOp ?: return
        if (curPath.isNotEmpty()) {
            val bounded = if (curLines.size > maxLinesPerFile) {
                curLines.take(maxLinesPerFile) + SimpleDiffLine(DiffLineKind.Header, "… 已省略 ${curLines.size - maxLinesPerFile} 行")
            } else {
                curLines.toList()
            }
            files += PatchFileSummary(op, curPath, curMoveTo, bounded, curAdded, curRemoved)
        }
        curOp = null
        curPath = ""
        curMoveTo = null
        curLines.clear()
        curAdded = 0
        curRemoved = 0
    }

    for (rawLine in patch.replace("\r\n", "\n").split('\n')) {
        when {
            rawLine.startsWith("*** Begin Patch") || rawLine.startsWith("*** End Patch") || rawLine == "*** End of File" -> Unit
            rawLine.startsWith("*** Update File:") -> {
                flush()
                curOp = "编辑"
                curPath = rawLine.removePrefix("*** Update File:").trim()
            }
            rawLine.startsWith("*** Add File:") -> {
                flush()
                curOp = "新建"
                curPath = rawLine.removePrefix("*** Add File:").trim()
            }
            rawLine.startsWith("*** Delete File:") -> {
                flush()
                curOp = "删除"
                curPath = rawLine.removePrefix("*** Delete File:").trim()
            }
            rawLine.startsWith("*** Move to:") -> {
                curMoveTo = rawLine.removePrefix("*** Move to:").trim()
                if (curOp == "编辑") curOp = "移动"
            }
            curOp != null -> {
                when {
                    rawLine.startsWith("@@") -> curLines += SimpleDiffLine(DiffLineKind.Header, rawLine)
                    rawLine.startsWith("+") -> {
                        curAdded++
                        curLines += SimpleDiffLine(DiffLineKind.Added, rawLine)
                    }
                    rawLine.startsWith("-") -> {
                        curRemoved++
                        curLines += SimpleDiffLine(DiffLineKind.Removed, rawLine)
                    }
                    else -> curLines += SimpleDiffLine(DiffLineKind.Context, rawLine)
                }
            }
        }
    }
    flush()
    return files
}

internal fun parseAwaitTaskRows(
    execution: ToolExecution,
    running: Boolean,
    knownTasks: Map<String, AsyncTaskView>,
): List<AwaitTaskRowView> {
    val argsObj = execution.call?.args as? JsonObject
    val resObj = execution.result?.result as? JsonObject
    val resultTaskMap = linkedMapOf<String, JsonObject>()
    (resObj?.get("tasks") as? JsonArray)?.forEach { elem ->
        val obj = elem as? JsonObject ?: return@forEach
        val id = obj.str("task_id")
        if (id.isNotEmpty()) resultTaskMap[id] = obj
    }
    val orderedIds = linkedSetOf<String>()
    (argsObj?.get("task_ids") as? JsonArray)?.forEach { elem ->
        val id = (elem as? JsonPrimitive)?.contentOrNull?.trim().orEmpty()
        if (id.isNotEmpty()) orderedIds += id
    }
    orderedIds += resultTaskMap.keys

    return orderedIds.map { taskId ->
        val shortId = taskId.take(6)
        val info = resultTaskMap[taskId]
        val known = knownTasks[taskId]
        val tool = info?.str("tool")?.ifEmpty { known?.tool.orEmpty() } ?: known?.tool.orEmpty()
        val isSubagent = isSubagentToolName(tool)
        val isShell = tool == "shell" || tool == "bash" || tool == "bash_session" ||
            (!isSubagent && known?.tool == "shell")
        val toolLabel = when (tool) {
            "browser_agent" -> "浏览器子代理"
            "computer_agent" -> "桌面操控子代理"
            "coding_agent" -> "编码子代理"
            "shell", "bash", "bash_session" -> "后台命令"
            else -> "后台任务"
        }
        val status = info?.str("status")?.ifEmpty { known?.status.orEmpty() }
            ?: known?.status
            ?: if (execution.result == null && running) "running" else ""
        val elapsedMs = info?.longVal("elapsed_ms")
        val exitCode = info?.intVal("exit_code") ?: known?.exitCode
        val stdoutBytes = info?.longVal("stdout_bytes") ?: known?.stdoutBytes ?: 0L
        val stderrBytes = info?.longVal("stderr_bytes") ?: known?.stderrBytes ?: 0L
        val nestedResult = info?.get("result") as? JsonObject
        val step = info?.intVal("step") ?: nestedResult?.intVal("steps")
        val shots = info?.intVal("screenshot_count")
            ?: (nestedResult?.get("screenshots") as? JsonArray)?.size
            ?: 0

        val knownTitle = known?.let {
            it.command.trim().ifEmpty { it.action.trim() }.ifEmpty { it.summary.trim() }
        }?.let { cleanShellPreview(it) }?.take(80).orEmpty()
        val resultSummary = (
            info?.str("action")?.ifEmpty { null }
                ?: nestedResult?.str("summary")?.ifEmpty { null }
                ?: info?.str("summary")?.ifEmpty { null }
            )?.lineSequence()?.firstOrNull()?.trim()?.take(90).orEmpty()

        val title = when {
            knownTitle.isNotEmpty() -> knownTitle
            resultSummary.isNotEmpty() -> resultSummary
            else -> "$toolLabel #$shortId"
        }
        val summary = if (knownTitle.isNotEmpty() && resultSummary.isNotEmpty() && resultSummary != knownTitle) {
            resultSummary
        } else {
            ""
        }

        val metaParts = buildList {
            if (isSubagent) add(toolLabel)
            add("#$shortId")
            elapsedMs?.takeIf { it >= 0L }?.let { add("耗时 ${formatElapsedMs(it)}") }
            step?.takeIf { it > 0 }?.let { add("$it 步") }
            if (shots > 0) add("$shots 张截图")
            if (stdoutBytes > 0L) add("out ${formatTaskByteCount(stdoutBytes)}")
            if (stderrBytes > 0L) add("err ${formatTaskByteCount(stderrBytes)}")
        }
        AwaitTaskRowView(
            taskId = taskId,
            tool = tool,
            title = title,
            summary = summary,
            status = status,
            exitCode = exitCode,
            metaLine = metaParts.joinToString(" · "),
            isShell = isShell,
            isSubagent = isSubagent,
        )
    }
}

internal fun awaitStatusLabel(status: String): String = when (status) {
    "reserved", "queued" -> "排队中"
    "running" -> "后台运行"
    "cancelling" -> "正在停止"
    "succeeded" -> "已完成"
    "failed" -> "失败"
    "timed_out" -> "已超时"
    "cancelled" -> "已取消"
    "partial" -> "部分完成"
    "interrupted" -> "已中断"
    else -> status.ifBlank { "未知" }
}

/** 渲染语义化工具展开详情；返回 true 表示已由语义视图处理，false 时回退到通用 JSON 展示。 */
@Composable
internal fun SemanticToolDetailBody(
    execution: ToolExecution,
    running: Boolean,
): Boolean {
    val rawName = execution.call?.name ?: execution.result?.name ?: return false
    return when (rawName) {
        "shell", "bash", "bash_session" -> {
            ShellToolDetailBody(execution = execution, running = running)
            true
        }
        "await_task" -> {
            AwaitTaskDetailBody(execution = execution, running = running)
            true
        }
        "cancel_task" -> {
            CancelTaskDetailBody(execution = execution)
            true
        }
        "Edit" -> {
            EditToolDetailBody(execution = execution)
            true
        }
        "apply_patch" -> {
            ApplyPatchDetailBody(execution = execution)
            true
        }
        "Read" -> {
            ReadToolDetailBody(execution = execution, running = running)
            true
        }
        "Write" -> {
            WriteToolDetailBody(execution = execution)
            true
        }
        "Grep", "Glob" -> {
            SearchToolDetailBody(rawName = rawName, execution = execution, running = running)
            true
        }
        else -> false
    }
}

@Composable
private fun SmallCopyChip(text: String, label: String = "复制") {
    val clipboard = LocalClipboardManager.current
    var copied by remember(text) { mutableStateOf(false) }
    LaunchedEffect(copied) {
        if (copied) {
            delay(1_500)
            copied = false
        }
    }
    Row(
        modifier = Modifier
            .clip(RoundedCornerShape(6.dp))
            .clickable {
                clipboard.setText(AnnotatedString(text))
                copied = true
            }
            .padding(horizontal = 6.dp, vertical = 2.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(3.dp),
    ) {
        Icon(
            imageVector = if (copied) Icons.Default.Check else Icons.Default.ContentCopy,
            contentDescription = label,
            tint = if (copied) Success else TextSubtle,
            modifier = Modifier.size(12.dp),
        )
        Text(
            text = if (copied) "已复制" else label,
            style = MaterialTheme.typography.labelSmall,
            color = if (copied) Success else TextSubtle,
        )
    }
}

@Composable
private fun ShellToolDetailBody(
    execution: ToolExecution,
    running: Boolean,
) {
    val isDark = LocalStockColors.current.isDark
    val argsObj = execution.call?.args as? JsonObject
    val resObj = execution.result?.result as? JsonObject
    val bgTaskId = backgroundTaskId(resObj)
    val command = argsObj?.rawStr("command").orEmpty().ifEmpty { argsObj?.rawStr("cmd").orEmpty() }.trim()
    val cwd = argsObj?.str("working_directory").orEmpty()
    val completed = execution.result != null
    val exitCode = resObj?.intVal("exit_code")
    val timedOut = resObj?.boolVal("timed_out") == true
    val rawStdout = resObj?.rawStr(if (bgTaskId != null) "stdout_tail" else "stdout").orEmpty()
    val rawStderr = resObj?.rawStr(if (bgTaskId != null) "stderr_tail" else "stderr").orEmpty()
    val errorText = resObj?.str("error").orEmpty()

    val openBg = LocalOpenBackgroundTask.current
    val openFg = LocalOpenForegroundShell.current
    val invId = execution.invocationId.orEmpty()
    val callId = (execution.call?.callId ?: execution.result?.callId).orEmpty()

    val cardShape = RoundedCornerShape(10.dp)
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(cardShape)
            .background(Card)
            .border(1.dp, Border, cardShape)
            .padding(10.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        // 顶栏：退出码 / 超时 / 复制 / 打开全屏终端弹窗
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            if (timedOut) {
                Text(
                    text = "执行超时",
                    style = MaterialTheme.typography.labelSmall.copy(fontWeight = FontWeight.Medium),
                    color = ToolWarningColor,
                    modifier = Modifier
                        .clip(RoundedCornerShape(5.dp))
                        .background(ToolWarningColor.copy(alpha = 0.14f))
                        .padding(horizontal = 6.dp, vertical = 2.dp),
                )
            } else if (exitCode != null) {
                val ok = exitCode == 0
                Text(
                    text = "exit $exitCode",
                    style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                    color = if (ok) Success else Danger,
                    modifier = Modifier
                        .clip(RoundedCornerShape(5.dp))
                        .background(if (ok) SuccessBg else DangerBg)
                        .padding(horizontal = 6.dp, vertical = 2.dp),
                )
            } else if (!completed && running) {
                Text(
                    text = "前台运行中",
                    style = MaterialTheme.typography.labelSmall.copy(fontWeight = FontWeight.Medium),
                    color = Primary,
                    modifier = Modifier
                        .clip(RoundedCornerShape(5.dp))
                        .background(PrimaryContainer.copy(alpha = 0.6f))
                        .padding(horizontal = 6.dp, vertical = 2.dp),
                )
            }
            Spacer(modifier = Modifier.weight(1f))
            if (command.isNotEmpty()) {
                SmallCopyChip(text = command, label = "复制命令")
            }
            if (bgTaskId != null && openBg != null) {
                Row(
                    modifier = Modifier
                        .clip(RoundedCornerShape(6.dp))
                        .background(PrimaryContainer.copy(alpha = 0.6f))
                        .clickable { openBg(bgTaskId) }
                        .padding(horizontal = 8.dp, vertical = 3.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    Text(
                        text = "终端详情",
                        style = MaterialTheme.typography.labelSmall.copy(fontWeight = FontWeight.Medium),
                        color = Primary,
                    )
                    Icon(
                        imageVector = Icons.AutoMirrored.Filled.KeyboardArrowRight,
                        contentDescription = null,
                        tint = Primary,
                        modifier = Modifier.size(13.dp),
                    )
                }
            } else if (openFg != null && invId.isNotEmpty() && callId.isNotEmpty()) {
                Row(
                    modifier = Modifier
                        .clip(RoundedCornerShape(6.dp))
                        .background(PrimaryContainer.copy(alpha = 0.6f))
                        .clickable {
                            openFg(
                                ForegroundShellRequest(
                                    invocationId = invId,
                                    callId = callId,
                                    command = command,
                                    workingDirectory = cwd,
                                    completed = completed,
                                    running = running && !completed,
                                    exitCode = exitCode,
                                    timedOut = timedOut,
                                    stdout = rawStdout,
                                    stderr = rawStderr,
                                ),
                            )
                        }
                        .padding(horizontal = 8.dp, vertical = 3.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    Text(
                        text = if (!completed && running) "实时输出" else "终端详情",
                        style = MaterialTheme.typography.labelSmall.copy(fontWeight = FontWeight.Medium),
                        color = Primary,
                    )
                    Icon(
                        imageVector = Icons.AutoMirrored.Filled.KeyboardArrowRight,
                        contentDescription = null,
                        tint = Primary,
                        modifier = Modifier.size(13.dp),
                    )
                }
            }
        }

        if (command.isNotEmpty()) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .background(CardVariant)
                    .heightIn(max = 120.dp)
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = 8.dp, vertical = 6.dp),
            ) {
                SelectionContainer {
                    Text(
                        text = "$ $command",
                        style = MaterialTheme.typography.bodySmall.copy(
                            fontFamily = FontFamily.Monospace,
                            fontSize = 11.5.sp,
                            lineHeight = 16.sp,
                        ),
                        color = TextPrimary,
                    )
                }
            }
        }

        if (cwd.isNotEmpty()) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Icon(
                    imageVector = Icons.Default.FolderOpen,
                    contentDescription = null,
                    tint = TextSubtle,
                    modifier = Modifier.size(12.dp),
                )
                Text(
                    text = cwd,
                    style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                    color = TextSubtle,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }

        if (errorText.isNotEmpty()) {
            Text(
                text = errorText,
                style = MaterialTheme.typography.bodySmall,
                color = Danger,
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .background(DangerBg)
                    .padding(8.dp),
            )
        }

        val combinedOut = buildString {
            if (rawStdout.isNotEmpty()) append(rawStdout)
            if (rawStderr.isNotEmpty()) {
                if (isNotEmpty()) append("\n")
                append(rawStderr)
            }
        }
        if (combinedOut.isNotBlank()) {
            val preview = remember(combinedOut) {
                val trimmed = if (combinedOut.length > 2400) combinedOut.take(2400) + "\n…（点击右上角「终端详情」查看完整输出）" else combinedOut
                parseAnsiAnnotatedString(trimmed, isDark = true, defaultColor = ShellInlineTextPrimary)
            }
            val termBg = if (isDark) ShellInlineSurfaceDark else ShellInlineSurfaceLight
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .background(termBg)
                    .heightIn(max = 180.dp)
                    .verticalScroll(rememberScrollState())
                    .padding(8.dp),
            ) {
                SelectionContainer {
                    Text(
                        text = preview,
                        style = MaterialTheme.typography.bodySmall.copy(
                            fontFamily = FontFamily.Monospace,
                            fontSize = 11.sp,
                            lineHeight = 16.sp,
                        ),
                        color = ShellInlineTextPrimary,
                    )
                }
            }
        } else if (completed && errorText.isEmpty() && bgTaskId == null) {
            Text(
                text = "命令已执行，无标准输出",
                style = MaterialTheme.typography.labelSmall,
                color = TextSubtle,
            )
        } else if (!completed && running) {
            Text(
                text = "命令执行中，点击右上角「实时输出」可查看终端日志流",
                style = MaterialTheme.typography.labelSmall,
                color = TextSubtle,
            )
        }
    }
}

@Composable
private fun AwaitTaskDetailBody(
    execution: ToolExecution,
    running: Boolean,
) {
    val knownTasks = LocalKnownTasksById.current
    val openBg = LocalOpenBackgroundTask.current
    val openSubagent = LocalOpenSubagentByTaskId.current
    val argsObj = execution.call?.args as? JsonObject
    val resObj = execution.result?.result as? JsonObject
    val waitFor = if (argsObj?.str("wait_for") == "all") "全部完成" else "任意完成"
    val timeoutSecs = argsObj?.intVal("timeout_seconds") ?: 60
    val timedOut = resObj?.boolVal("timed_out") == true
    val errorText = resObj?.str("error").orEmpty()
    val rows = remember(execution, running, knownTasks) {
        parseAwaitTaskRows(execution, running, knownTasks)
    }

    val shape = RoundedCornerShape(10.dp)
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(Card)
            .border(1.dp, Border, shape)
            .padding(10.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(
                text = "等待策略：$waitFor · 超时 ${timeoutSecs}s",
                style = MaterialTheme.typography.labelSmall,
                color = TextSubtle,
            )
            if (timedOut) {
                Text(
                    text = "等待超时",
                    style = MaterialTheme.typography.labelSmall.copy(fontWeight = FontWeight.Medium),
                    color = ToolWarningColor,
                    modifier = Modifier
                        .clip(RoundedCornerShape(5.dp))
                        .background(ToolWarningColor.copy(alpha = 0.14f))
                        .padding(horizontal = 6.dp, vertical = 2.dp),
                )
            }
        }
        if (errorText.isNotEmpty()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .background(DangerBg)
                    .padding(8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Icon(Icons.Default.ErrorOutline, contentDescription = null, tint = Danger, modifier = Modifier.size(14.dp))
                Text(errorText, style = MaterialTheme.typography.bodySmall, color = Danger)
            }
        }
        if (rows.isEmpty()) {
            Text("暂无关联后台任务", style = MaterialTheme.typography.bodySmall, color = TextSubtle)
        } else {
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                rows.forEach { row ->
                    val canJump = (row.isShell && openBg != null) || (row.isSubagent && openSubagent != null)
                    val icon = when (row.tool) {
                        "browser_agent" -> Icons.Default.Language
                        "computer_agent" -> Icons.Default.Computer
                        "coding_agent" -> Icons.Default.Code
                        "shell", "bash", "bash_session" -> Icons.Default.Terminal
                        else -> Icons.Default.Schedule
                    }
                    val (statusFg, statusBg) = when (row.status) {
                        "succeeded" -> Success to SuccessBg
                        "failed" -> Danger to DangerBg
                        "cancelling", "timed_out", "partial", "interrupted" -> ToolWarningColor to ToolWarningColor.copy(alpha = 0.14f)
                        "cancelled" -> TextMuted to CardVariant
                        else -> Primary to PrimaryContainer.copy(alpha = 0.65f)
                    }
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(8.dp))
                            .background(CardVariant.copy(alpha = 0.55f))
                            .border(1.dp, Border.copy(alpha = 0.7f), RoundedCornerShape(8.dp))
                            .then(
                                if (canJump) {
                                    Modifier.clickable {
                                        if (row.isShell) openBg?.invoke(row.taskId)
                                        else if (row.isSubagent) openSubagent?.invoke(row.taskId)
                                    }
                                } else Modifier,
                            )
                            .padding(horizontal = 8.dp, vertical = 7.dp),
                        verticalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            Icon(icon, contentDescription = null, tint = TextMuted, modifier = Modifier.size(14.dp))
                            Text(
                                text = row.title,
                                style = MaterialTheme.typography.bodySmall.copy(
                                    fontFamily = if (row.isShell) FontFamily.Monospace else FontFamily.Default,
                                    fontWeight = FontWeight.Medium,
                                ),
                                color = TextPrimary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.weight(1f),
                            )
                            if (row.status.isNotEmpty()) {
                                Text(
                                    text = awaitStatusLabel(row.status),
                                    style = MaterialTheme.typography.labelSmall.copy(fontWeight = FontWeight.Medium),
                                    color = statusFg,
                                    modifier = Modifier
                                        .clip(RoundedCornerShape(999.dp))
                                        .background(statusBg)
                                        .padding(horizontal = 6.dp, vertical = 1.dp),
                                )
                            }
                            if (canJump) {
                                Icon(
                                    imageVector = Icons.AutoMirrored.Filled.KeyboardArrowRight,
                                    contentDescription = "查看任务",
                                    tint = TextSubtle,
                                    modifier = Modifier.size(15.dp),
                                )
                            }
                        }
                        if (row.summary.isNotEmpty()) {
                            Text(
                                text = row.summary,
                                style = MaterialTheme.typography.labelSmall,
                                color = TextMuted,
                                maxLines = 2,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.padding(start = 20.dp),
                            )
                        }
                        Row(
                            modifier = Modifier.padding(start = 20.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            row.exitCode?.let { code ->
                                val ok = code == 0
                                Text(
                                    text = "exit $code",
                                    style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                                    color = if (ok) Success else Danger,
                                    modifier = Modifier
                                        .clip(RoundedCornerShape(4.dp))
                                        .background(if (ok) SuccessBg else DangerBg)
                                        .padding(horizontal = 5.dp, vertical = 1.dp),
                                )
                            }
                            if (row.metaLine.isNotEmpty()) {
                                Text(
                                    text = row.metaLine,
                                    style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                                    color = TextSubtle,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun CancelTaskDetailBody(execution: ToolExecution) {
    val argsObj = execution.call?.args as? JsonObject
    val resObj = execution.result?.result as? JsonObject
    val taskId = argsObj?.str("task_id").orEmpty().ifEmpty { resObj?.str("task_id").orEmpty() }
    val status = resObj?.str("status").orEmpty()
    val error = resObj?.str("error").orEmpty()
    val shape = RoundedCornerShape(10.dp)
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(Card)
            .border(1.dp, Border, shape)
            .padding(10.dp),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Text(
            text = buildString {
                append("目标任务 ")
                append(if (taskId.isNotEmpty()) "#${taskId.take(6)}" else "未知")
                if (status.isNotEmpty()) append(" · ${awaitStatusLabel(status)}")
            },
            style = MaterialTheme.typography.bodySmall,
            color = TextPrimary,
        )
        if (error.isNotEmpty()) {
            Text(error, style = MaterialTheme.typography.bodySmall, color = Danger)
        }
    }
}

@Composable
private fun DiffLinesBox(lines: List<SimpleDiffLine>) {
    val isDark = LocalStockColors.current.isDark
    val addedBg = if (isDark) DiffAddedBgDark else DiffAddedBgLight
    val removedBg = if (isDark) DiffRemovedBgDark else DiffRemovedBgLight
    val addedFg = if (isDark) DiffAddedFgDark else DiffAddedFgLight
    val removedFg = if (isDark) DiffRemovedFgDark else DiffRemovedFgLight
    val headerFg = Primary
    val contextFg = TextMuted
    val annotated = remember(lines, isDark, headerFg, contextFg) {
        buildAnnotatedString {
            lines.forEachIndexed { idx, line ->
                val bg = when (line.kind) {
                    DiffLineKind.Added -> addedBg
                    DiffLineKind.Removed -> removedBg
                    else -> Color.Unspecified
                }
                val fg = when (line.kind) {
                    DiffLineKind.Added -> addedFg
                    DiffLineKind.Removed -> removedFg
                    DiffLineKind.Header -> headerFg
                    DiffLineKind.Context -> contextFg
                }
                pushStyle(SpanStyle(color = fg, background = bg))
                append(line.text)
                pop()
                if (idx < lines.lastIndex) append('\n')
            }
        }
    }
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(8.dp))
            .background(CardVariant.copy(alpha = 0.55f))
            .heightIn(max = 220.dp)
            .verticalScroll(rememberScrollState())
            .horizontalScroll(rememberScrollState())
            .padding(horizontal = 8.dp, vertical = 6.dp),
    ) {
        SelectionContainer {
            Text(
                text = annotated,
                style = MaterialTheme.typography.bodySmall.copy(
                    fontFamily = FontFamily.Monospace,
                    fontSize = 11.sp,
                    lineHeight = 17.sp,
                ),
                softWrap = false,
            )
        }
    }
}

@Composable
private fun EditToolDetailBody(execution: ToolExecution) {
    val argsObj = execution.call?.args as? JsonObject
    val resObj = execution.result?.result as? JsonObject
    val path = argsObj?.str("path").orEmpty().ifEmpty { argsObj?.str("file_path").orEmpty() }
    val oldText = argsObj?.rawStr("old_string").orEmpty()
    val newText = argsObj?.rawStr("new_string").orEmpty()
    val error = resObj?.str("error").orEmpty()
    val (lines, added, removed) = remember(oldText, newText) {
        computeSimpleLineDiff(oldText, newText)
    }
    val shape = RoundedCornerShape(10.dp)
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(Card)
            .border(1.dp, Border, shape)
            .padding(10.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Text(
                text = path.ifEmpty { "文件修改" },
                style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace, fontWeight = FontWeight.Medium),
                color = TextPrimary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            if (added > 0) {
                Text(
                    text = "+$added",
                    style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                    color = Success,
                    modifier = Modifier.clip(RoundedCornerShape(4.dp)).background(SuccessBg).padding(horizontal = 5.dp, vertical = 1.dp),
                )
            }
            if (removed > 0) {
                Text(
                    text = "-$removed",
                    style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                    color = Danger,
                    modifier = Modifier.clip(RoundedCornerShape(4.dp)).background(DangerBg).padding(horizontal = 5.dp, vertical = 1.dp),
                )
            }
        }
        if (lines.isNotEmpty()) {
            DiffLinesBox(lines)
        }
        if (error.isNotEmpty()) {
            Text(error, style = MaterialTheme.typography.bodySmall, color = Danger)
        }
    }
}

@Composable
private fun ApplyPatchDetailBody(execution: ToolExecution) {
    val argsObj = execution.call?.args as? JsonObject
    val resObj = execution.result?.result as? JsonObject
    val patch = argsObj?.rawStr("patch").orEmpty()
    val error = resObj?.str("error").orEmpty()
    val files = remember(patch) { parseApplyPatchFiles(patch) }
    val shape = RoundedCornerShape(10.dp)
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(Card)
            .border(1.dp, Border, shape)
            .padding(10.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        if (files.isEmpty()) {
            Text(
                text = patch.take(1200).ifBlank { "无补丁内容" },
                style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace, fontSize = 11.sp),
                color = TextMuted,
            )
        } else {
            files.forEachIndexed { idx, file ->
                if (idx > 0) HorizontalDivider(color = Border.copy(alpha = 0.6f))
                Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(
                            text = file.op,
                            style = MaterialTheme.typography.labelSmall.copy(fontWeight = FontWeight.Medium),
                            color = Primary,
                            modifier = Modifier
                                .clip(RoundedCornerShape(4.dp))
                                .background(PrimaryContainer.copy(alpha = 0.55f))
                                .padding(horizontal = 5.dp, vertical = 1.dp),
                        )
                        Text(
                            text = file.displayPath,
                            style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                            color = TextPrimary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f),
                        )
                        if (file.added > 0) {
                            Text(
                                text = "+${file.added}",
                                style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                                color = Success,
                                modifier = Modifier.clip(RoundedCornerShape(4.dp)).background(SuccessBg).padding(horizontal = 5.dp, vertical = 1.dp),
                            )
                        }
                        if (file.removed > 0) {
                            Text(
                                text = "-${file.removed}",
                                style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                                color = Danger,
                                modifier = Modifier.clip(RoundedCornerShape(4.dp)).background(DangerBg).padding(horizontal = 5.dp, vertical = 1.dp),
                            )
                        }
                    }
                    if (file.lines.isNotEmpty()) {
                        DiffLinesBox(file.lines)
                    }
                }
            }
        }
        if (error.isNotEmpty()) {
            Text(error, style = MaterialTheme.typography.bodySmall, color = Danger)
        }
    }
}

@Composable
private fun ReadToolDetailBody(execution: ToolExecution, running: Boolean) {
    val argsObj = execution.call?.args as? JsonObject
    val resObj = execution.result?.result as? JsonObject
    val path = argsObj?.str("path").orEmpty().ifEmpty { argsObj?.str("file_path").orEmpty() }
    val offset = argsObj?.intVal("offset")
    val limit = argsObj?.intVal("limit")
    val content = resObj?.rawStr("content").orEmpty()
    val error = resObj?.str("error").orEmpty()
    val rangeLabel = when {
        offset != null && limit != null -> "L$offset..L${offset + limit - 1}"
        offset != null -> "从 L$offset 起"
        limit != null -> "前 $limit 行"
        else -> ""
    }
    val shape = RoundedCornerShape(10.dp)
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(Card)
            .border(1.dp, Border, shape)
            .padding(10.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Text(
                text = path.ifEmpty { "读取文件" },
                style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace, fontWeight = FontWeight.Medium),
                color = TextPrimary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            if (rangeLabel.isNotEmpty()) {
                Text(rangeLabel, style = MaterialTheme.typography.labelSmall, color = TextSubtle)
            }
            if (content.isNotEmpty()) {
                SmallCopyChip(text = content)
            }
        }
        when {
            error.isNotEmpty() -> Text(error, style = MaterialTheme.typography.bodySmall, color = Danger)
            content.isNotEmpty() -> {
                val preview = if (content.length > 3000) content.take(3000) + "\n…（已截断）" else content
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(8.dp))
                        .background(CardVariant)
                        .heightIn(max = 180.dp)
                        .verticalScroll(rememberScrollState())
                        .horizontalScroll(rememberScrollState())
                        .padding(8.dp),
                ) {
                    SelectionContainer {
                        Text(
                            text = preview,
                            style = MaterialTheme.typography.bodySmall.copy(
                                fontFamily = FontFamily.Monospace,
                                fontSize = 11.sp,
                                lineHeight = 16.sp,
                            ),
                            color = TextMuted,
                            softWrap = false,
                        )
                    }
                }
            }
            execution.result == null && running -> Text("正在读取…", style = MaterialTheme.typography.labelSmall, color = TextSubtle)
            else -> Text("文件内容为空", style = MaterialTheme.typography.labelSmall, color = TextSubtle)
        }
    }
}

@Composable
private fun WriteToolDetailBody(execution: ToolExecution) {
    val argsObj = execution.call?.args as? JsonObject
    val resObj = execution.result?.result as? JsonObject
    val path = argsObj?.str("path").orEmpty().ifEmpty { argsObj?.str("file_path").orEmpty() }
    val content = argsObj?.rawStr("content").orEmpty()
    val bytes = resObj?.longVal("bytes_written") ?: content.toByteArray().size.toLong()
    val lineCount = if (content.isEmpty()) 0 else content.count { it == '\n' } + 1
    val error = resObj?.str("error").orEmpty()
    val shape = RoundedCornerShape(10.dp)
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(Card)
            .border(1.dp, Border, shape)
            .padding(10.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Text(
                text = path.ifEmpty { "写入文件" },
                style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace, fontWeight = FontWeight.Medium),
                color = TextPrimary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            Text(
                text = "$lineCount 行 · ${formatTaskByteCount(bytes).ifEmpty { "0B" }}",
                style = MaterialTheme.typography.labelSmall,
                color = TextSubtle,
            )
            if (content.isNotEmpty()) SmallCopyChip(text = content)
        }
        if (error.isNotEmpty()) {
            Text(error, style = MaterialTheme.typography.bodySmall, color = Danger)
        } else if (content.isNotEmpty()) {
            val preview = if (content.length > 2400) content.take(2400) + "\n…（已截断）" else content
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .background(CardVariant)
                    .heightIn(max = 180.dp)
                    .verticalScroll(rememberScrollState())
                    .horizontalScroll(rememberScrollState())
                    .padding(8.dp),
            ) {
                SelectionContainer {
                    Text(
                        text = preview,
                        style = MaterialTheme.typography.bodySmall.copy(
                            fontFamily = FontFamily.Monospace,
                            fontSize = 11.sp,
                            lineHeight = 16.sp,
                        ),
                        color = TextMuted,
                        softWrap = false,
                    )
                }
            }
        }
    }
}

@Composable
private fun SearchToolDetailBody(rawName: String, execution: ToolExecution, running: Boolean) {
    val argsObj = execution.call?.args as? JsonObject
    val resObj = execution.result?.result as? JsonObject
    val pattern = argsObj?.str("pattern").orEmpty().ifEmpty { argsObj?.str("query").orEmpty() }
    val path = argsObj?.str("path").orEmpty()
    val error = resObj?.str("error").orEmpty()
    val outputLines = remember(resObj) {
        buildList {
            (resObj?.get("files") as? JsonArray)?.forEach { elem ->
                (elem as? JsonPrimitive)?.contentOrNull?.takeIf { it.isNotBlank() }?.let { add(it) }
            }
            (resObj?.get("matches") as? JsonArray)?.forEach { elem ->
                when (elem) {
                    is JsonPrimitive -> elem.contentOrNull?.takeIf { it.isNotBlank() }?.let { add(it) }
                    is JsonObject -> {
                        val file = elem.str("path").ifEmpty { elem.str("file") }
                        val line = elem.intVal("line")
                        val text = elem.str("text").ifEmpty { elem.str("content") }
                        val formatted = buildString {
                            if (file.isNotEmpty()) append(file)
                            if (line != null) append(":$line")
                            if (text.isNotEmpty()) {
                                if (isNotEmpty()) append("  ")
                                append(text)
                            }
                        }
                        if (formatted.isNotEmpty()) add(formatted)
                    }
                    else -> Unit
                }
            }
            if (isEmpty()) {
                val rawOut = resObj?.rawStr("output").orEmpty().ifEmpty { resObj?.rawStr("content").orEmpty() }
                if (rawOut.isNotBlank()) addAll(rawOut.lines().filter { it.isNotBlank() })
            }
        }
    }
    val shape = RoundedCornerShape(10.dp)
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(Card)
            .border(1.dp, Border, shape)
            .padding(10.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Text(
                text = buildString {
                    append(if (rawName == "Glob") "查找 " else "搜索 ")
                    append(pattern.ifEmpty { "*" })
                    if (path.isNotEmpty()) append(" · $path")
                },
                style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace, fontWeight = FontWeight.Medium),
                color = TextPrimary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            if (outputLines.isNotEmpty()) {
                Text("${outputLines.size} 项", style = MaterialTheme.typography.labelSmall, color = TextSubtle)
            }
        }
        when {
            error.isNotEmpty() -> Text(error, style = MaterialTheme.typography.bodySmall, color = Danger)
            outputLines.isNotEmpty() -> {
                val joined = outputLines.take(80).joinToString("\n") +
                    if (outputLines.size > 80) "\n… 还有 ${outputLines.size - 80} 项" else ""
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(8.dp))
                        .background(CardVariant)
                        .heightIn(max = 180.dp)
                        .verticalScroll(rememberScrollState())
                        .horizontalScroll(rememberScrollState())
                        .padding(8.dp),
                ) {
                    SelectionContainer {
                        Text(
                            text = joined,
                            style = MaterialTheme.typography.bodySmall.copy(
                                fontFamily = FontFamily.Monospace,
                                fontSize = 11.sp,
                                lineHeight = 16.sp,
                            ),
                            color = TextMuted,
                            softWrap = false,
                        )
                    }
                }
            }
            execution.result == null && running -> Text("正在搜索…", style = MaterialTheme.typography.labelSmall, color = TextSubtle)
            else -> Text("无匹配结果", style = MaterialTheme.typography.labelSmall, color = TextSubtle)
        }
    }
}
