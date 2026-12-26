package com.arloor.tuka.feature.agent

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import com.arloor.tuka.core.agent.AgentEvent
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.intOrNull

internal enum class WorkCommandKind { Plan, Coding }

internal data class WorkCommand(val kind: WorkCommandKind, val label: String, val body: String)

private val workCommandPattern = Regex("""^(/plan|/coding)(?:\s+([\s\S]+))?$""")

internal fun parseWorkCommand(text: String): WorkCommand? {
    val (command, rest) = workCommandPattern.matchEntire(text.trim())?.destructured ?: return null
    if (command == "/coding") return WorkCommand(WorkCommandKind.Coding, "编码子代理", rest)
    return WorkCommand(WorkCommandKind.Plan, "Plan", rest.ifBlank { "进入 Plan 模式" })
}

internal enum class WorkStatus(val label: String) {
    Historical("历史版本"), Current("当前版本"),
}

internal data class WorkTodoItem(val id: String, val content: String, val status: String, val reason: String)

internal enum class WorkTodoState { Active, Blocked, Finished }

internal data class WorkCard(
    val key: String,
    val location: ToolPartLocation,
    val kind: String,
    val title: String,
    val heading: String,
    val revision: Int,
    val markdown: String,
    val status: WorkStatus,
    val artifactId: String = "",
    val path: String = "",
    val unavailable: Boolean = false,
    val source: String = "",
    val summary: String = "",
    val workId: String,
    val todos: List<WorkTodoItem> = emptyList(),
    val todoState: WorkTodoState = WorkTodoState.Active,
) {
    val active: Boolean get() = kind == "todos" && todoState != WorkTodoState.Finished
}

private fun JsonObject.field(name: String) = (get(name) as? JsonPrimitive)?.content.orEmpty()

internal fun isSuccessfulTodosExecution(execution: ToolExecution): Boolean {
    val call = execution.call ?: return false
    if (call.name != "update_todos") return false
    val todos = (call.args as? JsonObject)?.get("todos") as? JsonArray ?: return false
    val saved = execution.result?.result as? JsonObject ?: return false
    if (todos.isEmpty() || saved["error"]?.let { it != JsonNull } == true) return false
    val workId = saved["work_id"] as? JsonPrimitive
    val revision = saved["revision"] as? JsonPrimitive
    val count = saved["count"] as? JsonPrimitive
    val completed = saved["completed"] as? JsonPrimitive
    val active = saved["active"] as? JsonPrimitive
    return (workId?.isString == true && workId.content.isNotBlank() &&
        revision?.isString == false && revision.intOrNull != null) ||
        (count?.isString == false && count.intOrNull == todos.size &&
            completed?.isString == false && completed.intOrNull != null &&
            active?.isString == false && active.booleanOrNull != null)
}

internal fun todoCardFromExecution(execution: ToolExecution, replyStart: Int): WorkCard? {
    val location = execution.callLocation ?: return null
    val call = execution.call ?: return null
    if (!isSuccessfulTodosExecution(execution)) return null
    val args = call.args as? JsonObject ?: return null
    val saved = execution.result?.result as? JsonObject ?: return null
    val todos = (args["todos"] as? JsonArray).orEmpty().filterIsInstance<JsonObject>().map {
        val reason = (it["reason"] as? JsonPrimitive)?.contentOrNull.orEmpty()
        WorkTodoItem(it.field("id"), it.field("content"), it.field("status"), reason)
    }
    if (todos.isEmpty()) return null
    val revision = (saved["revision"] as? JsonPrimitive)?.takeUnless { it.isString }?.intOrNull
    val savedId = (saved["work_id"] as? JsonPrimitive)?.takeIf { it.isString && revision != null }
        ?.content?.takeIf { it.isNotBlank() }
    val id = savedId ?: "reply-$replyStart"
    val done = todos.count { it.status == "completed" }
    val total = todos.size
    val blocked = todos.firstOrNull { it.status == "blocked" }
    val state = when {
        todos.all { it.status == "completed" || it.status == "cancelled" } -> WorkTodoState.Finished
        blocked != null -> WorkTodoState.Blocked
        else -> WorkTodoState.Active
    }
    val progress = "任务清单 $done/$total"
    val heading = when {
        state == WorkTodoState.Finished -> if (done == total) "✓ $done 项已完成"
            else "已结束 · $done 完成 · ${total - done} 取消"
        blocked != null -> {
            val content = blocked.content.trim()
            val reason = blocked.reason.trim()
            buildString {
                append("$progress · 阻塞")
                if (content.isNotEmpty()) append(" · $content")
                if (reason.isNotEmpty()) append("：$reason")
            }
        }
        else -> {
            val current = todos.firstOrNull { it.status == "in_progress" }
                ?: todos.firstOrNull { it.status == "pending" }
            val content = current?.content.orEmpty().trim()
            if (content.isEmpty()) progress else "$progress · $content"
        }
    }
    val version = if (savedId != null) "$revision" else "${location.eventIndex}:${location.partIndex}"
    return WorkCard(
        key = "$id:todos:$version",
        location = location,
        kind = "todos",
        title = heading,
        heading = heading,
        revision = revision ?: 0,
        markdown = "",
        status = WorkStatus.Current,
        workId = id,
        todos = todos,
        todoState = state,
    )
}

internal fun workCards(events: List<AgentEvent>, index: ToolExecutionIndex): List<WorkCard> {
    val seen = mutableSetOf<String>()
    var replyStart = 0
    val replyStarts = IntArray(events.size)
    events.forEachIndexed { eventIndex, event ->
        if (event.isUser) replyStart = eventIndex + 1
        replyStarts[eventIndex] = replyStart
    }
    return index.byCallLocation.values.toList().asReversed().mapNotNull { execution ->
        val location = execution.callLocation ?: return@mapNotNull null
        val call = execution.call ?: return@mapNotNull null
        val args = call.args as? JsonObject ?: return@mapNotNull null
        val saved = execution.result?.result as? JsonObject ?: return@mapNotNull null
        if (saved["error"]?.let { it != JsonNull } == true) return@mapNotNull null
        if (call.name == "update_todos") {
            val card = todoCardFromExecution(execution, replyStarts.getOrElse(location.eventIndex) { 0 })
                ?: return@mapNotNull null
            if (!seen.add("${card.workId}:todos")) return@mapNotNull null
            return@mapNotNull card
        }
        if (call.name != "write_artifact") return@mapNotNull null
        val revision = (saved["revision"] as? JsonPrimitive)?.intOrNull ?: return@mapNotNull null
        val kind = saved.field("type").trim().ifBlank { args.field("type").trim() }.ifBlank { "implementation_plan" }
        val label = when (kind) {
            "walkthrough" -> "完工说明"
            "implementation_plan" -> "实施方案"
            else -> return@mapNotNull null
        }
        val title = args.field("title")
        val artifactId = saved.field("artifact_id")
        val id = artifactId.ifBlank { saved.field("work_id") }.ifBlank { call.callId.orEmpty().ifBlank { "${location.eventIndex}:${location.partIndex}" } }
        val latest = seen.add(artifactId.ifBlank { kind })
        val status = if (latest) WorkStatus.Current else WorkStatus.Historical
        WorkCard(
            key = "$id:$kind:$revision",
            location = location,
            kind = kind,
            title = title,
            heading = "$label · $title",
            revision = revision,
            markdown = args.field("content"),
            status = status,
            artifactId = artifactId,
            path = saved.field("file_path"),
            unavailable = saved.field("file_unavailable") == "true",
            source = saved.field("source"),
            summary = args.field("summary"),
            workId = id,
        )
    }
}

@Composable
internal fun WorkBadge(label: String, emphasized: Boolean = false) {
    val colors = MaterialTheme.colorScheme
    Text(
        text = label,
        style = MaterialTheme.typography.labelSmall,
        color = if (emphasized) colors.onPrimaryContainer else colors.onSurfaceVariant,
        modifier = Modifier
            .background(if (emphasized) colors.primaryContainer else colors.surfaceVariant, RoundedCornerShape(8.dp))
            .padding(horizontal = 8.dp, vertical = 4.dp),
    )
}

@Composable
internal fun WorkDocument(card: WorkCard, expanded: Boolean, onOpen: () -> Unit) {
    val colors = MaterialTheme.colorScheme
    val background = colors.surfaceVariant.copy(alpha = 0.55f)
    if (card.kind == "todos") {
        val warning = if (colors.surface.luminance() < 0.5f) Color(0xFFF59E0B) else Color(0xFFB45309)
        val headingColor = when (card.todoState) {
            WorkTodoState.Active -> colors.onSurface
            WorkTodoState.Blocked -> warning
            WorkTodoState.Finished -> colors.onSurfaceVariant
        }
        Surface(modifier = Modifier.fillMaxWidth(), shape = RoundedCornerShape(14.dp), color = background) {
            Column {
                Row(
                    Modifier.fillMaxWidth()
                        .testTag("agent.todos.${card.workId}")
                        .semantics { stateDescription = if (expanded) "已展开" else "已收起" }
                        .clickable(role = Role.Button, onClick = onOpen)
                        .padding(12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(card.heading, Modifier.weight(1f), color = headingColor, style = MaterialTheme.typography.titleSmall,
                        maxLines = 2, overflow = TextOverflow.Ellipsis)
                    Icon(
                        imageVector = if (expanded) Icons.Default.KeyboardArrowDown else Icons.AutoMirrored.Filled.KeyboardArrowRight,
                        contentDescription = null,
                        tint = headingColor,
                    )
                }
                AnimatedVisibility(visible = expanded) {
                    Column {
                        HorizontalDivider(color = colors.outlineVariant.copy(alpha = 0.5f))
                        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            card.todos.forEach { todo ->
                                val (mark, color) = when (todo.status) {
                                    "in_progress" -> "◉" to colors.primary
                                    "blocked" -> "阻塞" to warning
                                    "completed" -> "✓" to colors.onSurfaceVariant
                                    "cancelled" -> "取消" to colors.onSurfaceVariant
                                    else -> "○" to colors.onSurface
                                }
                                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                    Box(Modifier.width(34.dp), contentAlignment = Alignment.Center) {
                                        Text(mark, color = color, style = MaterialTheme.typography.bodyMedium)
                                    }
                                    Column(Modifier.weight(1f)) {
                                        Text(todo.content, color = color, style = MaterialTheme.typography.bodyMedium,
                                            fontWeight = if (todo.status == "in_progress") FontWeight.SemiBold else null)
                                        if (todo.reason.isNotBlank()) {
                                            Text(todo.reason, color = color, style = MaterialTheme.typography.bodySmall)
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        return
    }
    Surface(
        onClick = onOpen,
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(14.dp),
        color = background,
    ) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(card.heading, Modifier.weight(1f), style = MaterialTheme.typography.titleSmall,
                    maxLines = 2, overflow = TextOverflow.Ellipsis)
                Text("  ›", style = MaterialTheme.typography.titleLarge)
            }
            if (card.summary.isNotBlank()) Text(card.summary, maxLines = 2, overflow = TextOverflow.Ellipsis,
                style = MaterialTheme.typography.bodyMedium)
            WorkBadge("v${card.revision} · ${card.status.label}", card.status == WorkStatus.Current)
        }
    }
}

@Composable
internal fun WorkReader(
    card: WorkCard,
    enabled: Boolean,
    draft: String,
    close: () -> Unit,
    execute: () -> Unit,
    executeWithCoding: (() -> Unit)? = null,
    revise: () -> Unit,
    body: @Composable () -> Unit,
) {
    // Bound the reader by the host's usable area, not the floating window's display height.
    val host = androidx.compose.ui.platform.LocalView.current
    val height = with(androidx.compose.ui.platform.LocalDensity.current) {
        val frame = android.graphics.Rect()
        host.getWindowVisibleDisplayFrame(frame)
        frame.height().toDp()
    }
    Dialog(onDismissRequest = close, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        Surface(Modifier.fillMaxWidth().height(height)) {
            Column(Modifier.safeDrawingPadding()) {
                Row(Modifier.fillMaxWidth().padding(start = 16.dp), verticalAlignment = Alignment.CenterVertically) {
                    Text("v${card.revision} · ${card.status.label}",
                        Modifier.weight(1f), style = MaterialTheme.typography.titleMedium)
                    TextButton(onClick = close) { Text("关闭") }
                }
                HorizontalDivider()
                Column(Modifier.weight(1f).fillMaxWidth().verticalScroll(rememberScrollState()).padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Text(card.heading, style = MaterialTheme.typography.titleLarge)
                    if (card.source.isNotBlank()) WorkBadge("已导入")
                    if (card.unavailable) Text("文件不可用")
                    body()
                    if (card.path.isNotBlank()) {
                        val context = androidx.compose.ui.platform.LocalContext.current
                        TextButton(onClick = {
                            context.getSystemService(android.content.ClipboardManager::class.java)
                                ?.setPrimaryClip(android.content.ClipData.newPlainText("Tuka", card.path))
                            android.widget.Toast.makeText(context, "已复制服务端路径，请在同一目标使用", android.widget.Toast.LENGTH_SHORT).show()
                        }) { Text("复制服务端路径") }
                    }
                }
                if (card.kind == "implementation_plan") {
                    HorizontalDivider()
                    if (draft.isNotBlank()) Text("执行附注：$draft", Modifier.padding(horizontal = 16.dp, vertical = 4.dp),
                        style = MaterialTheme.typography.bodySmall, maxLines = 2, overflow = TextOverflow.Ellipsis)
                    Column(
                        modifier = Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 8.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            OutlinedButton(
                                onClick = revise,
                                modifier = Modifier.weight(1f),
                            ) {
                                Text("提出修改", maxLines = 1, overflow = TextOverflow.Ellipsis)
                            }
                            Button(
                                enabled = enabled,
                                onClick = execute,
                                modifier = Modifier.weight(1f),
                            ) {
                                Text(
                                    if (draft.isBlank()) "按此方案执行" else "附注并执行",
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        }
                        if (executeWithCoding != null) {
                            FilledTonalButton(
                                enabled = enabled,
                                onClick = executeWithCoding,
                                modifier = Modifier.fillMaxWidth().testTag("agent.plan.executeWithCoding"),
                            ) {
                                Text(
                                    if (draft.isBlank()) "编码子代理执行" else "附注交由编码子代理",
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
