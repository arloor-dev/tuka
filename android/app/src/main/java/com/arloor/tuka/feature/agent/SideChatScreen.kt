package com.arloor.tuka.feature.agent

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import com.arloor.tuka.core.agent.SideChatListItem

internal val AgentUiState.canCreateSideChat: Boolean
    get() = activeSessionId != null && sideParent == null && capabilities?.features?.let { it.sessionRunsV1 && it.sideChatsV1 } == true

@Composable
internal fun SessionControls(ui: AgentUiState, side: (String, String, String) -> Unit, action: (String, String?) -> Unit) {
    val parent = ui.sideParent
    val sid = ui.activeSessionId
    var show by remember(sid) { mutableStateOf(false) }
    var selected by remember(sid) { mutableStateOf<SideChatListItem?>(null) }
    var deleting by remember { mutableStateOf(false) }
    var title by remember { mutableStateOf("") }
    val snap = ui.runSnapshot
    snap?.lastRunError?.let { error ->
        Text(when (error.code) {
            "delivery_unknown" -> "原渠道投递未确认，请先核对，不会自动重发"
            "interrupted", "needs_review" -> "上次运行中断，请核对历史和已执行的操作"
            else -> "上次运行未完成 · ${error.code}"
        })
    }
    if (ui.uncreatedSessions.isNotEmpty()) {
        var visible by remember(ui.activeTarget.id) { mutableStateOf(false) }
        TextButton({ visible = true }, Modifier.testTag("agent.queue.pending")) {
            Text("未建会话 · ${ui.uncreatedSessions.size} 条待核对")
        }
        if (visible) AlertDialog(onDismissRequest = { visible = false }, title = { Text("尚未建成的会话") }, text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                ui.uncreatedSessions.forEach { pending ->
                    val item = pending.queue.firstOrNull() ?: return@forEach
                    Text("${item.origin} · ${pending.pauseReason} ${item.errorCode} ${item.input?.message.orEmpty()}", maxLines = 3)
                    Row {
                        when (item.state) {
                            "queued" -> TextButton({ action("resume", item.itemId) }) { Text("恢复") }
                            "blocked" -> if (item.errorCode == "lease_expired") {
                                TextButton({ action("take_over", item.itemId) }) { Text("以当前设备权限接管") }
                            } else TextButton({ action("retry_blocked", item.itemId) }) { Text("重试") }
                            "needs_review" -> TextButton({ action("resolve_review", item.itemId) }) { Text("已核对，不重发") }
                        }
                        if (item.state in setOf("queued", "blocked")) {
                            TextButton({ action("remove", item.itemId) }) { Text("移除") }
                        }
                    }
                }
            }
        }, confirmButton = { TextButton({ visible = false }) { Text("关闭") } })
    }
    val rejected = snap?.queue?.firstOrNull()?.takeIf { it.state == "blocked" && it.errorCode == "model_switch_context_exceeded" }
    if (rejected != null) {
        Text("${rejected.input?.chatModel?.id ?: "跟随设置"} 上下文不足 · 原模型 ${rejected.previousModel}")
    }
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
        if (snap != null && snap.queue.isNotEmpty()) {
            val head = snap.queue.first()
            if (snap.active?.canSteer == true && head.origin == "client" && head.state == "queued" &&
                head.input?.mode != "plan" && head.input?.images.isNullOrEmpty() && head.input?.files.isNullOrEmpty()) {
                TextButton({ action("convert_to_steer", head.itemId) }, Modifier.testTag("agent.queue.${head.itemId}.steer")) { Text("实时引导") }
            } else if (snap.active == null && head.state == "queued" && snap.pauseReason.isNotEmpty()) {
                TextButton({ action("send_now", head.itemId) }, Modifier.testTag("agent.queue.${head.itemId}.now")) { Text("仅发送此条") }
            }
            when (head.state) {
                "blocked" -> {
                    if (rejected != null) TextButton({ action("retry_previous_model", head.itemId) },
                        Modifier.testTag("agent.queue.${head.itemId}.previous")) { Text("改回原模型") }
                    if (head.errorCode == "lease_expired") {
                        TextButton({ action("take_over", head.itemId) }) { Text("以当前设备权限接管") }
                    } else TextButton({ action("retry_blocked", head.itemId) }) { Text(if (rejected != null) "重试" else "重试 · ${head.errorCode}") }
                }
                "needs_review" -> TextButton({ action("resolve_review", head.itemId) }) { Text("已核对，放弃重发") }
                "editing" -> Text("编辑中")
                else -> if (snap.pauseReason.isNotEmpty()) {
                    TextButton({ action("resume", null) }, Modifier.testTag("agent.queue.resume")) { Text("恢复 · ${snap.pauseReason}") }
                } else TextButton({ action("pause", null) }, Modifier.testTag("agent.queue.pause")) { Text("暂停队列") }
            }
        }
        if (parent != null) {
            TextButton({ side("back", parent, "") }, Modifier.testTag("agent.side.back")) { Text("返回主聊") }
        } else if (sid != null && ui.canCreateSideChat) {
            TextButton({ side("list", sid, ""); show = true }, Modifier.testTag("agent.side.list")) { Text("侧聊") }
        }
    }
    if (show && sid != null) AlertDialog(onDismissRequest = { show = false }, title = { Text("侧聊") }, text = {
        Column(Modifier.verticalScroll(rememberScrollState())) {
            ui.sides.forEach { item ->
                Row(Modifier.fillMaxWidth()) {
                    TextButton({ show = false; side("open", item.id, "") }, Modifier.weight(1f).testTag("agent.side.${item.id}.open")) {
                        Text((if (item.unread) "● " else "") + item.title + (if (item.running) " · 运行中" else "") + (if (item.queueDepth > 0) " · 待发 ${item.queueDepth} ${item.pauseReason}" else ""), maxLines = 2)
                    }
                    TextButton({ selected = item; title = item.title; deleting = false }, Modifier.testTag("agent.side.${item.id}.rename")) { Text("改名") }
                    TextButton({ selected = item; deleting = true }, Modifier.testTag("agent.side.${item.id}.delete")) { Text("删除") }
                }
            }
        }
    }, confirmButton = {
        TextButton({ show = false; side("new", sid, "") }, Modifier.testTag("agent.side.new")) { Text("新建侧聊") }
    }, dismissButton = { TextButton({ show = false }) { Text("关闭") } })
    selected?.let { item ->
        AlertDialog(onDismissRequest = { selected = null }, title = { Text(if (deleting) "删除侧聊？" else "侧聊标题") }, text = {
            if (deleting) Text("${item.title}，将清除 ${item.queueDepth} 条待发消息。") else OutlinedTextField(title, { title = it }, Modifier.testTag("agent.side.title"))
        }, confirmButton = {
            TextButton({ side(if (deleting) "delete" else "rename", item.id, title.trim()); selected = null }, Modifier.testTag("agent.side.confirm"), enabled = deleting || title.isNotBlank()) { Text("确认") }
        }, dismissButton = { TextButton({ selected = null }) { Text("取消") } })
    }
}
