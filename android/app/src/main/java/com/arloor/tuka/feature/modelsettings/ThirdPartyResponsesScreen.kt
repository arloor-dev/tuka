package com.arloor.tuka.feature.modelsettings

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.*
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import androidx.compose.ui.platform.LocalContext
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
    val context = LocalContext.current
    val value = draft.value
    fun update(next: ResponsesConnection) { draft = draft.copy(value = next) }
    val dirty = draft != initial
    val patch = buildResponsesPatch(draft)
    val error = validateResponsesDraft(draft, settings.thirdPartyResponses)
    val immediate = !dirty && !state.saving
    SettingsPage("responses.editor", if (draft.create) "添加三方连接" else "编辑三方连接", vm, state, back,
        dirty, error == null && patch.isNotEmpty(), undo = { draft = initial }, save = { vm.save(patch, back) },
        actions = {
            if (original.hasApiKey && id != settings.defaultModel) Action("responses.default", "设为默认", immediate) { action = "default" }
        }) {
        Panel("responses.connection") {
            Heading("基础连接")
            Field("responses.name", "连接名称", value.name, "公司网关 / 本地反代") { update(value.copy(name = it)) }
            Field("responses.baseUrl", "API 根地址", value.baseUrl, "https://…/v1", readonly = !draft.create) {
                update(value.copy(baseUrl = it, catalogSendKey = false))
            }
            if (!draft.create) {
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
                    Hint("创建后不可修改，更换请新建")
                    Action("responses.copy", if (copied) "已复制" else "复制 Base URL") {
                        val clipboard = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                        clipboard.setPrimaryClip(ClipData.newPlainText("Base URL", original.baseUrl))
                        copied = true
                    }
                }
            }
            if (value.hasApiKey) Badge("密钥已保存", Success)
            Field("responses.key", "API Key", draft.key, if (value.hasApiKey) "留空保持现有密钥" else "填写 API Key",
                secret = true) { draft = draft.copy(key = it) }
            if (dirty && error != null && !draft.invalidLimits) Hint(error, Danger)
        }
        Panel("responses.models") {
            Heading("模型与目录")
            val problem = draft.connectionError() ?: if (draft.preview && draft.key.isBlank() && value.catalogUrl.isBlank())
                "预览默认目录须填写新密钥，或保存后拉取" else null
            ModelFields(vm, state, id, draft.request(), draft.preview, problem, value.model, value.thinkingLevel) { model, level ->
                update(value.copy(model = model, thinkingLevel = if (model != value.model && model == original.model) original.thinkingLevel else level))
            }
            Item("responses.advanced", if (advanced) "收起高级目录设置" else "高级目录设置", expanded = advanced) { advanced = !advanced }
            if (advanced) {
                Field("responses.catalogUrl", "模型目录 URL（可选）", value.catalogUrl, "完整地址，可带查询参数") {
                    update(value.copy(catalogUrl = it, catalogSendKey = false))
                }
                if (draft.cross) {
                    Toggle("responses.catalogSendKey", "向此跨源目录发送 API Key（仅限可信地址）", draft.sendKey) {
                        update(value.copy(catalogSendKey = it))
                    }
                    if (draft.sendKey) Hint("仅向你信任的目录发送密钥。远程更换目录须提供不同的新密钥，或先停用连接。", Warning)
                }
            }
        }
        Panel("responses.limits") {
            Heading("Token 上限与服务端工具")
            Toggle("responses.override", "本地覆盖上限", draft.override) {
                draft = draft.copy(override = it, input = "", output = "")
            }
            if (draft.override) {
                Field("responses.input", "本地输入上限", draft.input, "0–100,000,000", number = true) { draft = draft.copy(input = it) }
                Field("responses.output", "本地输出上限", draft.output, "0–100,000,000", number = true) { draft = draft.copy(output = it) }
                Hint("留空或 0 表示自动")
                if (draft.invalidLimits) Hint("输入和输出上限须为 0–100,000,000 的整数", Danger)
            }
            Toggle("responses.webSearch", "服务端工具 · web_search", "web_search" in value.hostedTools) {
                update(value.copy(hostedTools = if (it) listOf("web_search") else emptyList()))
            }
            Hint("模型目录声明优先。未声明时，开启使用服务端搜索，关闭使用统一联网搜索。")
        }
        if (!draft.create) Panel("responses.danger") {
            Heading("危险操作")
            Hint("停用或删除后，使用该连接的旧会话无法继续对话。", Danger)
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
                if (original.hasApiKey) Action("responses.disable", "停用（清除密钥）", immediate, Danger) { action = "disable" }
                else Spacer(Modifier.weight(1f))
                OutlinedButton({ action = "remove" }, Modifier.tag("responses.remove"), enabled = immediate,
                    border = BorderStroke(1.dp, Danger)) { Text("删除连接", color = Danger) }
            }
        }
    }
    if (action.isNotBlank()) {
        val verb = when (action) { "default" -> "设为默认"; "remove" -> "删除连接"; else -> "停用连接" }
        val makeDefault = action == "default"
        Confirm("responses.confirm", "$verb？", if (makeDefault) "将「${original.name}」用于新对话、飞书和定时任务。"
            else "操作将清除密钥。使用「${original.name}」的旧会话将无法继续对话。",
            verb, { action = "" }, !makeDefault) {
            vm.save(connectionAction(id, action), back)
            action = ""
        }
    }
}
