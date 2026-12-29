@file:OptIn(ExperimentalMaterial3Api::class)

package com.arloor.tuka.feature.modelsettings

import androidx.compose.foundation.layout.*
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.OpenInNew
import androidx.compose.material.icons.automirrored.filled.Undo
import androidx.compose.material.icons.filled.DeleteOutline
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalUriHandler
import com.arloor.tuka.core.agent.*
import com.arloor.tuka.ui.*

@Composable
internal fun ProviderConfigScreen(id: String, vm: ModelSettingsViewModel, state: ModelSettingsState, back: () -> Unit) {
    val settings = state.settings ?: return
    val initial = settings.source(id)
    var source by remember(settings) { mutableStateOf(initial) }
    val drafts = remember(settings) { mutableStateMapOf<String, ProviderDraft>() }
    val saved = settings.provider(source)
    val draft = drafts[source] ?: ProviderDraft(source, saved)
    val value = draft.value
    fun update(next: ProviderView) { drafts[source] = draft.copy(value = next) }
    val patch = buildProviderPatch(settings, draft)
    val error = validateProvider(settings, draft)
    val uri = LocalUriHandler.current
    val oauth = source == "openaiOAuth"
    val modes = when {
        id == "openai" && state.permissions.manageOAuth -> listOf("openaiOAuth" to "ChatGPT 订阅额度", "openai" to "API Key")
        id == "gemini" -> listOf("googleAiStudio" to "Google AI Studio", "gemini" to "Vertex AI")
        else -> emptyList()
    }
    val dirty = patch.isNotEmpty() || drafts.any { (mode, d) -> d != ProviderDraft(mode, settings.provider(mode)) }
    SettingsPage("provider.$id", agentModelLabel(id), vm, state, back, dirty, error == null && patch.isNotEmpty(),
        undo = { source = initial; drafts.clear() }, save = { vm.save(patch) }) {
        if (modes.isNotEmpty()) {
            SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth().tag("modes")) {
                modes.forEachIndexed { i, (mode, label) ->
                    SegmentedButton(
                        selected = source == mode,
                        onClick = { source = mode },
                        shape = SegmentedButtonDefaults.itemShape(i, modes.size),
                        modifier = Modifier.tag("mode.$mode"),
                    ) {
                        Text(label, maxLines = 1)
                    }
                }
            }
            if (drafts.any { (mode, d) -> mode != source && d != ProviderDraft(mode, settings.provider(mode)) }) {
                CalloutStrip("另一认证方式有未保存更改。保存时仅应用当前方式，其他草稿将被放弃。", Warning)
            }
        }
        key(source) {
            if (oauth) {
                OAuthAccounts(vm, state, dirty)
            } else {
                if (id == "opencode-go") NoticeBanner(
                    "填写订阅工作区的 API Key。使用 DeepSeek 时，请在 OpenCode 隐私设置中开启「允许使用托管在中国的模型」。",
                    BannerTone.Info,
                    Modifier.tag("opencode.info"),
                )
                Panel("credentials") {
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
                        Heading("连接凭据")
                        if (id == "deepseek") {
                            OutlineChipButton("createKey", "创建 API Key", trailingIcon = Icons.AutoMirrored.Filled.OpenInNew, tone = Primary, borderColor = Primary.copy(alpha = 0.35f)) {
                                uri.openUri("https://platform.deepseek.com/api_keys")
                            }
                        }
                    }
                    if (saved.hasApiKey) {
                        Row(
                            Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Badge(
                                if (draft.clear) "保存后清除密钥" else "已保存 ${saved.apiKeyMasked}",
                                if (draft.clear) Warning else Success,
                                showDot = !draft.clear,
                            )
                            OutlineChipButton(
                                id = "clearKey",
                                title = if (draft.clear) "撤销清除" else "清除密钥",
                                icon = if (draft.clear) Icons.AutoMirrored.Filled.Undo else Icons.Default.DeleteOutline,
                                tone = if (draft.clear) Primary else Danger,
                                borderColor = if (draft.clear) Primary.copy(alpha = 0.35f) else DangerBorder,
                            ) {
                                drafts[source] = draft.copy(clear = !draft.clear, key = "")
                            }
                        }
                    }
                    if (!draft.clear) Field(
                        id = "apiKey",
                        label = if (source == "gemini") "Vertex AI API Key（可选）" else "API Key",
                        value = draft.key,
                        hint = if (saved.hasApiKey) "留空保持现有密钥" else "填写 API Key",
                        secret = true,
                    ) { drafts[source] = draft.copy(key = it) }
                    if (source == "gemini") {
                        Field("project", "GCP Project ID", value.project, clearable = true) { update(value.copy(project = it)) }
                        Field("location", "Location", value.location, "global", clearable = true) { update(value.copy(location = it)) }
                        Field("credentialsFile", "服务账号 / ADC JSON 路径", value.credentialsFile, clearable = true) {
                            update(value.copy(credentialsFile = it))
                        }
                        Hint("填写运行 Tuka 宿主机上的 JSON 路径，留空自动使用该机 gcloud ADC。", TextSubtle)
                    }
                    if (source != "googleAiStudio" && source != "opencode-go") {
                        val hint = when (id) {
                            "deepseek" -> "https://api.deepseek.com"
                            "openai" -> "https://api.openai.com/v1"
                            "grok" -> "https://api.x.ai/v1"
                            else -> "可选"
                        }
                        Field("baseUrl", "Base URL", value.baseUrl, hint, clearable = true) { update(value.copy(baseUrl = it)) }
                        if (value.baseUrl != saved.baseUrl) {
                            CalloutStrip("仅填写可信地址。新密钥须与旧密钥不同，环境变量提供的凭据须在宿主机修改。", Warning)
                        }
                    }
                    if (error != null) CalloutStrip(error, Danger)
                }
            }
            Panel("modelCard") {
                Heading("模型与思考")
                if (id == "deepseek") {
                    Hint("固定使用模型：${saved.recommended(source)}", TextSubtle)
                    ThinkingChips(listOf("low", "high"), value.thinkingLevel.ifEmpty { "high" }, null) {
                        update(value.copy(thinkingLevel = it))
                    }
                } else {
                    val preview = source != initial || draft.key.isNotBlank() || draft.clear || value.baseUrl != saved.baseUrl ||
                        value.project != saved.project || value.location != saved.location || value.credentialsFile != saved.credentialsFile
                    val problem = when {
                        draft.clear -> "撤销清除后可拉取模型"
                        value.project != saved.project || value.location != saved.location || value.credentialsFile != saved.credentialsFile ->
                            "项目、区域或 JSON 路径更改后，请先保存再拉取目录"
                        value.baseUrl.isBlank() && saved.baseUrl.isNotBlank() -> "恢复默认地址后，请先保存再拉取目录"
                        value.baseUrl != saved.baseUrl && draft.key.isBlank() -> "预览新地址须填写新密钥"
                        else -> validateRemoteBaseUrlEdit(saved, draft)
                    }
                    if (oauth && error != null) CalloutStrip(error, Danger)
                    ModelFields(
                        vm, state, id, draft.request(), preview, problem, value.model, value.thinkingLevel,
                        saved.recommended(source), saved,
                    ) { model, thinking ->
                        update(value.copy(model = model, thinkingLevel = thinking))
                    }
                }
            }
            if (id == "opencode-go" && !dirty && (saved.hasApiKey || id in state.runtime.models)) {
                OpenCodeUsageCard(state.openCode) { vm.refreshUsage(only = id) }
            }
        }
    }
}
