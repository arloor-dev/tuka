package com.arloor.tuka.feature.modelsettings

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.DeleteOutline
import androidx.compose.material.icons.filled.KeyOff
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.arloor.tuka.core.agent.ResponsesConnection
import com.arloor.tuka.ui.*

@Composable
internal fun ThirdPartyResponsesScreen(id: String, vm: ModelSettingsViewModel, state: ModelSettingsState, back: () -> Unit) {
    val settings = state.settings ?: return
    val original = if (id == "new") ResponsesConnection() else settings.thirdPartyResponses.find { it.id == id }
    if (original == null) {
        LaunchedEffect(Unit) { back() }
        return
    }
    val initial = ResponsesDraft(original)
    var draft by remember(original) { mutableStateOf(initial) }
    var advanced by remember(original) { mutableStateOf(original.catalogUrl.isNotBlank()) }
    var action by remember { mutableStateOf("") }
    var copied by remember { mutableStateOf(false) }
    var limitsSummary by remember { mutableStateOf("拉取模型后显示 Token 上限") }
    val context = LocalContext.current
    val value = draft.value
    fun update(next: ResponsesConnection) { draft = draft.copy(value = next) }
    val dirty = draft != initial
    val patch = buildResponsesPatch(draft)
    val error = validateResponsesDraft(draft, settings.thirdPartyResponses)
    val immediate = !dirty && !state.saving

    SettingsPage(
        id = "responses.editor",
        title = if (draft.create) "添加三方连接" else "编辑三方连接",
        vm = vm,
        state = state,
        back = back,
        dirty = dirty,
        valid = error == null && patch.isNotEmpty(),
        undo = { draft = initial },
        save = { vm.save(patch, back) },
        actions = {
            if (original.hasApiKey && id != settings.defaultModel) {
                TonalButton("responses.default", "设为默认", enabled = immediate) { action = "default" }
            }
        },
    ) {
        Panel("responses.connection") {
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
                Heading("基础连接")
                if (value.hasApiKey) Badge("密钥已保存", Success, showDot = true)
            }
            Field("responses.name", "连接名称", value.name, "公司网关 / 本地反代", clearable = true) {
                update(value.copy(name = it))
            }
            if (draft.create) {
                Field("responses.baseUrl", "API 根地址", value.baseUrl, "https://…/v1", clearable = true) {
                    update(value.copy(baseUrl = it, catalogSendKey = false))
                }
                Hint("填写含版本路径的根地址，创建后不可修改。", TextSubtle)
            } else {
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
                        Text("API 根地址", style = MaterialTheme.typography.labelMedium, color = TextMuted)
                        Text("创建后不可修改", style = MaterialTheme.typography.labelSmall, color = TextSubtle)
                    }
                    val boxShape = RoundedCornerShape(10.dp)
                    Row(
                        modifier = Modifier.fillMaxWidth().clip(boxShape).background(CardVariant)
                            .border(0.75.dp, Border, boxShape).tag("responses.baseUrl")
                            .padding(start = SpacingMd, end = 4.dp, top = 4.dp, bottom = 4.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(SpacingSm),
                    ) {
                        Text(
                            original.baseUrl,
                            style = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
                            color = TextPrimary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f),
                        )
                        IconButton(
                            onClick = {
                                val clipboard = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                                clipboard.setPrimaryClip(ClipData.newPlainText("Base URL", original.baseUrl))
                                copied = true
                            },
                            modifier = Modifier.size(36.dp).tag("responses.copy"),
                        ) {
                            Icon(
                                if (copied) Icons.Default.Check else Icons.Default.ContentCopy,
                                contentDescription = if (copied) "已复制" else "复制 Base URL",
                                tint = if (copied) Success else TextMuted,
                                modifier = Modifier.size(17.dp),
                            )
                        }
                    }
                }
            }
            Field(
                id = "responses.key",
                label = "API Key",
                value = draft.key,
                hint = if (value.hasApiKey) "留空保持现有密钥" else "填写 Bearer API Key",
                secret = true,
            ) { draft = draft.copy(key = it) }
            if (dirty && error != null && !draft.invalidLimits) CalloutStrip(error, Danger)
        }

        Panel("responses.models") {
            Heading("模型与目录")
            val problem = draft.connectionError() ?: if (draft.preview && draft.key.isBlank() && value.catalogUrl.isBlank())
                "预览默认目录须填写新密钥，或保存后拉取" else null
            ModelFields(
                vm, state, id, draft.request(), draft.preview, problem, value.model, value.thinkingLevel,
                onLimitsChange = { limitsSummary = it },
            ) { model, level ->
                update(value.copy(model = model, thinkingLevel = if (model != value.model && model == original.model) original.thinkingLevel else level))
            }
            HorizontalDivider(color = Border.copy(alpha = 0.7f))
            GroupRow(
                id = "responses.advanced",
                title = "高级目录设置",
                subtitle = if (value.catalogUrl.isBlank()) "可选自定义模型目录 URL" else value.catalogUrl,
                expanded = advanced,
                horizontalPadding = 0.dp,
            ) { advanced = !advanced }
            if (advanced) {
                Field("responses.catalogUrl", "模型目录 URL（可选）", value.catalogUrl, "完整地址，可带查询参数", clearable = true) {
                    update(value.copy(catalogUrl = it, catalogSendKey = false))
                }
                if (draft.cross) {
                    Toggle("responses.catalogSendKey", "向此跨源目录发送 API Key", draft.sendKey, subtitle = "仅限可信地址") {
                        update(value.copy(catalogSendKey = it))
                    }
                    if (draft.sendKey) {
                        CalloutStrip("仅向你信任的目录发送密钥。远程更换目录须提供不同的新密钥，或先停用连接。", Warning)
                    }
                }
            }
        }

        Panel("responses.limits") {
            Heading("Token 上限与服务端工具")
            val stripShape = RoundedCornerShape(10.dp)
            Box(
                modifier = Modifier.fillMaxWidth().clip(stripShape).background(CardVariant)
                    .padding(horizontal = SpacingMd, vertical = 9.dp),
            ) {
                Hint(limitsSummary, TextMuted)
            }
            Toggle("responses.override", "本地覆盖上限", draft.override) {
                draft = draft.copy(override = it, input = "", output = "")
            }
            if (draft.override) {
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(SpacingSm)) {
                    Box(Modifier.weight(1f)) {
                        Field("responses.input", "输入上限", draft.input, "自动", number = true) { draft = draft.copy(input = it) }
                    }
                    Box(Modifier.weight(1f)) {
                        Field("responses.output", "输出上限", draft.output, "自动", number = true) { draft = draft.copy(output = it) }
                    }
                }
                Hint("留空或 0 表示自动（范围 0–100,000,000）。", TextSubtle)
                if (draft.invalidLimits) CalloutStrip("输入和输出上限须为 0–100,000,000 的整数", Danger)
            }
            HorizontalDivider(color = Border.copy(alpha = 0.7f))
            Toggle(
                id = "responses.webSearch",
                title = "服务端工具 · web_search",
                subtitle = "目录声明优先；关闭时走统一联网搜索",
                checked = "web_search" in value.hostedTools,
            ) {
                update(value.copy(hostedTools = if (it) listOf("web_search") else emptyList()))
            }
        }

        if (!draft.create) {
            GroupedCard("responses.danger", borderColor = DangerBorder) {
                Column(Modifier.padding(SpacingLg), verticalArrangement = Arrangement.spacedBy(SpacingMd)) {
                    Heading("危险操作")
                    Hint("停用或删除后，使用该连接的旧会话无法继续对话。", Danger)
                    Row(
                        Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(SpacingSm),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        if (original.hasApiKey) {
                            OutlineChipButton(
                                id = "responses.disable",
                                title = "停用连接",
                                icon = Icons.Default.KeyOff,
                                enabled = immediate,
                                tone = Warning,
                                borderColor = WarningBorder,
                            ) { action = "disable" }
                        }
                        Spacer(Modifier.weight(1f))
                        OutlineChipButton(
                            id = "responses.remove",
                            title = "删除连接",
                            icon = Icons.Default.DeleteOutline,
                            enabled = immediate,
                            tone = Danger,
                            borderColor = Danger,
                        ) { action = "remove" }
                    }
                }
            }
        }
    }

    if (action.isNotBlank()) {
        val verb = when (action) { "default" -> "设为默认"; "remove" -> "删除连接"; else -> "停用连接" }
        val makeDefault = action == "default"
        Confirm(
            id = "responses.confirm",
            title = "$verb？",
            message = if (makeDefault) "将「${original.name}」用于新对话、飞书和定时任务。"
                else "操作将清除密钥。使用「${original.name}」的旧会话将无法继续对话。",
            confirm = verb,
            dismiss = { action = "" },
            danger = !makeDefault,
        ) {
            vm.save(connectionAction(id, action), back)
            action = ""
        }
    }
}
