package com.anonymous.stocknative.nativeapp.feature.agent

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import com.anonymous.stocknative.nativeapp.core.agent.AgentEvent
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.intOrNull

internal enum class WorkCommandKind { Plan, Approve, Keep }

internal data class WorkCommand(val kind: WorkCommandKind, val label: String, val body: String, val ticket: String? = null)

private val workCommandPattern = Regex("""^(/plan|/approve|/keep)(?:\s+([\s\S]+))?$""")
private val workTicketPattern = Regex(
    """^([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})(?:\s+([\s\S]+))?$""",
    RegexOption.IGNORE_CASE,
)

internal fun parseWorkCommand(text: String): WorkCommand? {
    val (command, rest) = workCommandPattern.matchEntire(text.trim())?.destructured ?: return null
    val ticket = workTicketPattern.matchEntire(rest)
    return when {
        command == "/plan" -> WorkCommand(WorkCommandKind.Plan, "Plan", rest.ifBlank { "进入 Plan 模式" })
        command == "/approve" && ticket != null ->
            WorkCommand(WorkCommandKind.Approve, "✓ 已批准实施方案，开始执行", ticket.groupValues[2], ticket.groupValues[1])
        command == "/keep" && (rest.isEmpty() || ticket?.groupValues?.get(2) == "") ->
            WorkCommand(WorkCommandKind.Keep, "已仅保留实施方案，退出计划模式", "", ticket?.groupValues?.get(1))
        else -> null
    }
}

internal fun approvalCommand(ticket: String, draft: String): String {
    val note = draft.trim()
    return if (note.isEmpty()) "/approve $ticket" else "/approve $ticket $note"
}

internal enum class WorkStatus(val label: String) {
    Pending("待审阅"), Approved("已批准"), Kept("已保留"), Historical("历史版本"), Current("当前版本"),
}

internal data class WorkCard(
    val key: String,
    val location: ToolPartLocation,
    val kind: String,
    val title: String,
    val heading: String,
    val revision: Int,
    val markdown: String,
    val status: WorkStatus,
    val ticket: String? = null,
    val artifactId: String = "",
    val path: String = "",
    val unavailable: Boolean = false,
    val source: String = "",
    val summary: String = "",
    val active: Boolean = false,
    val workId: String,
) {
    val approval: String? get() = ticket?.takeIf { status == WorkStatus.Pending }?.let { approvalCommand(it, "") }
}

private fun JsonObject.field(name: String) = (get(name) as? JsonPrimitive)?.content.orEmpty()

internal fun workCards(events: List<AgentEvent>, index: ToolExecutionIndex): List<WorkCard> {
    val seen = mutableSetOf<String>()
    val planTickets = mutableMapOf<Int, String>()
    for (execution in index.byCallLocation.values) {
        val call = execution.call ?: continue
        if (call.name != "write_artifact" || (call.args as? JsonObject)?.field("type") != "implementation_plan") continue
        val location = execution.resultLocation ?: continue
        val saved = execution.result?.result as? JsonObject ?: continue
        if (saved.field("work_id").isBlank() || (saved["revision"] as? JsonPrimitive)?.intOrNull == null) continue
        val approval = parseWorkCommand(saved.field("approval"))
        if (approval?.kind == WorkCommandKind.Approve && approval.body.isEmpty() && approval.ticket != null) {
            planTickets[location.eventIndex] = approval.ticket
        }
    }
    var reviewing = false
    var pendingTicket: String? = null
    var lastKeep = -1
    val commands = events.mapIndexedNotNull { eventIndex, event ->
        planTickets[eventIndex]?.let {
            reviewing = true
            pendingTicket = it
        }
        val command = (when {
            event.isUser -> parseWorkCommand(event.text)
            event.author == "system" && event.parts.any { it.type == "work_mode" && it.status == "auto" } ->
                WorkCommand(WorkCommandKind.Keep, "", "")
            else -> null
        }) ?: return@mapIndexedNotNull null
        when (command.kind) {
            WorkCommandKind.Plan -> reviewing = true
            WorkCommandKind.Approve -> {
                if (command.ticket != pendingTicket) return@mapIndexedNotNull null
                reviewing = false
            }
            WorkCommandKind.Keep -> {
                if (!reviewing || (command.ticket != null && command.ticket != pendingTicket)) return@mapIndexedNotNull null
                reviewing = false
                if (event.isUser) lastKeep = eventIndex
            }
        }
        pendingTicket = null
        eventIndex to command
    }
    return index.byCallLocation.values.toList().asReversed().mapNotNull { execution ->
        val location = execution.callLocation ?: return@mapNotNull null
        val call = execution.call ?: return@mapNotNull null
        val args = call.args as? JsonObject ?: return@mapNotNull null
        val saved = execution.result?.result as? JsonObject ?: return@mapNotNull null
        val id = saved.field("work_id").ifBlank { return@mapNotNull null }
        val revision = (saved["revision"] as? JsonPrimitive)?.intOrNull ?: return@mapNotNull null
        if (call.name == "update_todos") {
            if ((execution.resultLocation ?: location).eventIndex < lastKeep) return@mapNotNull null
            val todos = (args["todos"] as? JsonArray)?.filterIsInstance<JsonObject>() ?: return@mapNotNull null
            if (!seen.add("$id:todos")) return@mapNotNull null
            val done = todos.count { it.field("status") == "completed" }
            val current = todos.firstOrNull { it.field("status") == "in_progress" }
                ?: todos.firstOrNull { it.field("status") == "blocked" }
            val active = when (current?.field("status")) {
                "blocked" -> "阻塞 · ${current.field("content")}"
                else -> current?.field("content").orEmpty()
            }
            val heading = "任务清单 $done/${todos.size}" + if (active.isBlank()) "" else " · $active"
            val body = todos.joinToString("\n\n") {
                val mark = when (it.field("status")) {
                    "completed" -> "✓"
                    "in_progress" -> "◉"
                    "blocked" -> "阻塞"
                    "cancelled" -> "取消"
                    else -> "○"
                }
                val reason = it.field("reason")
                "$mark  ${it.field("content")}" + if (reason.isBlank()) "" else " · $reason"
            }
            return@mapNotNull WorkCard("$id:todos:$revision", location, "todos", heading, heading, revision, body, WorkStatus.Current,
                active = todos.any { it.field("status") != "completed" && it.field("status") != "cancelled" },
                workId = id,
            )
        }
        if (call.name != "write_artifact") return@mapNotNull null
        val kind = args.field("type")
        val label = when (kind) {
            "walkthrough" -> "完工说明"
            "implementation_plan" -> "实施方案"
            else -> return@mapNotNull null
        }
        val title = args.field("title")
        val ticket = parseWorkCommand(saved.field("approval"))
            ?.takeIf { kind == "implementation_plan" && it.kind == WorkCommandKind.Approve && it.body.isEmpty() }
            ?.ticket
        val artifactId = saved.field("artifact_id")
        val latest = seen.add(artifactId.ifBlank { kind })
        val close = if (latest && ticket != null) commands.firstOrNull { (eventIndex, command) ->
            eventIndex > (execution.resultLocation ?: location).eventIndex &&
                (command.kind == WorkCommandKind.Plan || command.ticket == ticket ||
                    (command.kind == WorkCommandKind.Keep && command.ticket == null))
        }?.second else null
        val status = when {
            !latest -> WorkStatus.Historical
            artifactId.isNotBlank() && ticket != null && events.drop((execution.resultLocation ?: location).eventIndex + 1).any {
                it.isUser && parseWorkCommand(it.text)?.let { cmd -> cmd.kind == WorkCommandKind.Approve && cmd.ticket == ticket } == true
            } -> WorkStatus.Approved
            close?.kind == WorkCommandKind.Plan -> WorkStatus.Historical
            close?.kind == WorkCommandKind.Approve -> WorkStatus.Approved
            close?.kind == WorkCommandKind.Keep -> WorkStatus.Kept
            ticket != null -> WorkStatus.Pending
            else -> WorkStatus.Current
        }
        WorkCard("$id:$kind:$revision", location, kind, title, "$label · $title", revision, args.field("content"), status, ticket, artifactId, saved.field("file_path"), saved.field("file_unavailable") == "true", saved.field("source"), args.field("summary"), workId = id)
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
internal fun WorkDocument(card: WorkCard, onOpen: () -> Unit) {
    Surface(
        onClick = onOpen,
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(14.dp),
        color = MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.55f),
    ) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(verticalAlignment = androidx.compose.ui.Alignment.CenterVertically) {
                Text(card.heading, Modifier.weight(1f), style = MaterialTheme.typography.titleSmall,
                    maxLines = 2, overflow = TextOverflow.Ellipsis)
                Text("  ›", style = MaterialTheme.typography.titleLarge)
            }
            if (card.kind != "todos") {
                if (card.summary.isNotBlank()) Text(card.summary, maxLines = 2, overflow = TextOverflow.Ellipsis,
                    style = MaterialTheme.typography.bodyMedium)
                WorkBadge("v${card.revision} · ${card.status.label}", card.status == WorkStatus.Pending)
            }
        }
    }
}

@Composable
internal fun WorkReader(
    card: WorkCard,
    canReview: Boolean,
    enabled: Boolean,
    draft: String,
    close: () -> Unit,
    approve: () -> Unit,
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
                Row(Modifier.fillMaxWidth().padding(start = 16.dp), verticalAlignment = androidx.compose.ui.Alignment.CenterVertically) {
                    Text(if (card.kind == "todos") "任务清单" else "v${card.revision} · ${card.status.label}",
                        Modifier.weight(1f), style = MaterialTheme.typography.titleMedium)
                    TextButton(onClick = close) { Text("关闭") }
                }
                HorizontalDivider()
                Column(Modifier.weight(1f).fillMaxWidth().verticalScroll(rememberScrollState()).padding(16.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Text(card.heading, style = MaterialTheme.typography.titleLarge)
                    if (card.source.isNotBlank()) WorkBadge("已导入")
                    if (card.unavailable) Text("文件不可用")
                    if (card.kind == "todos") Text(card.markdown) else body()
                    if (card.path.isNotBlank()) {
                        val context = androidx.compose.ui.platform.LocalContext.current
                        TextButton(onClick = {
                            context.getSystemService(android.content.ClipboardManager::class.java)
                                ?.setPrimaryClip(android.content.ClipData.newPlainText("Tuka", card.path))
                            android.widget.Toast.makeText(context, "已复制服务端路径，请在同一目标使用", android.widget.Toast.LENGTH_SHORT).show()
                        }) { Text("复制服务端路径") }
                    }
                }
                if (canReview) {
                    HorizontalDivider()
                    if (draft.isNotBlank()) Text("执行附注：$draft", Modifier.padding(horizontal = 16.dp, vertical = 4.dp),
                        style = MaterialTheme.typography.bodySmall, maxLines = 2, overflow = TextOverflow.Ellipsis)
                    Row(Modifier.fillMaxWidth().padding(8.dp), horizontalArrangement = Arrangement.SpaceEvenly) {
                        TextButton(onClick = revise) { Text("提出修改") }
                        Button(enabled = enabled, onClick = approve) { Text(if (draft.isBlank()) "批准并执行" else "附注并批准") }
                    }
                } else if (card.kind == "implementation_plan" && card.artifactId.isNotBlank() && !card.unavailable) {
                    TextButton(onClick = revise, modifier = Modifier.fillMaxWidth()) { Text("基于此版修订") }
                }
            }
        }
    }
}
