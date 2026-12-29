package com.arloor.tuka.feature.modelsettings

import com.arloor.tuka.core.agent.*
import kotlinx.serialization.json.*
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull

internal data class ProviderDraft(
    val source: String,
    val value: ProviderView,
    val key: String = "",
    val clear: Boolean = false,
) {
    fun request() = ProviderCatalogRequest(source, key.trim(), baseUrl = if (key.isBlank()) "" else value.baseUrl.trim())
    override fun toString() = "ProviderDraft($source)"
}

internal fun validateRemoteBaseUrlEdit(old: ProviderView, draft: ProviderDraft): String? {
    val url = draft.value.baseUrl.trim()
    if (url.trimEnd('/') == old.baseUrl.trimEnd('/')) return null
    if (old.hasApiKey && draft.key.isBlank() && !draft.clear) {
        return "远程修改 Base URL 时须同时填写新 API Key 或清除已保存密钥"
    }
    if (old.credentialsFile.isNotBlank() && old.credentialsFile == draft.value.credentialsFile.trim()) {
        return "远程修改 Base URL 时须更换或清空原 JSON 路径"
    }
    return if (url.isNotBlank() && !validUrl(url, catalog = false, builtin = true)) "请填写有效的 API 根地址" else null
}

private fun validModel(id: String) = id.isNotEmpty() && id.toByteArray().size <= 256 &&
    id.none { it.isWhitespace() || it.isISOControl() }

internal fun validateProvider(settings: PublicSettings, draft: ProviderDraft): String? {
    val old = settings.provider(draft.source)
    return when {
        draft.source == "googleAiStudio" && !settings.useGoogleAiStudio &&
            draft.key.isBlank() && (!old.hasApiKey || draft.clear) -> "切换为 Google AI Studio 前请填写 API Key"
        draft.value.model.isNotBlank() && !validModel(draft.value.model.trim()) -> "模型 ID 不能包含空白或超过 256 字节"
        else -> validateRemoteBaseUrlEdit(old, draft)
    }
}

internal fun buildProviderPatch(settings: PublicSettings, draft: ProviderDraft) = buildJsonObject {
    val source = draft.source
    val old = settings.provider(source)
    val value = draft.value
    val oauth = source == "openaiOAuth"
    if (source in listOf("googleAiStudio", "gemini") && settings.source("gemini") != source) {
        put("useGoogleAiStudio", source == "googleAiStudio")
    }
    val fields = buildJsonObject {
        if ((source == "openai" || oauth) && settings.source("openai") != source) {
            put("authMode", if (oauth) "chatgpt_oauth" else "api_key")
        }
        if (!oauth) {
            if (draft.clear) put("clearApiKey", true)
            else if (draft.key.isNotBlank()) put("apiKey", draft.key.trim())
            if (value.baseUrl.trim() != old.baseUrl) put("baseUrl", value.baseUrl.trim())
            if (source == "gemini") {
                if (value.project.trim() != old.project) put("project", value.project.trim())
                if (value.location.trim() != old.location) put("location", value.location.trim())
                if (value.credentialsFile.trim() != old.credentialsFile) put("credentialsFile", value.credentialsFile.trim())
            }
        }
        val changed = source != "deepseek" && value.model.trim() != old.model
        if (changed) put(if (oauth) "oauthModel" else "model", value.model.trim())
        if (changed || value.thinkingLevel != old.thinkingLevel) {
            put(if (oauth) "oauthThinkingLevel" else "thinkingLevel", value.thinkingLevel)
        }
    }
    if (fields.isNotEmpty()) put(if (oauth) "openai" else source, fields)
}

internal fun isCrossOriginCatalog(base: String, catalog: String): Boolean {
    val a = base.toHttpUrlOrNull() ?: return false
    val b = catalog.toHttpUrlOrNull() ?: return false
    return a.scheme != b.scheme || a.host != b.host || a.port != b.port
}

private fun validUrl(raw: String, catalog: Boolean, builtin: Boolean = false): Boolean {
    if (raw.toByteArray().size > 2048 || raw.any { it == '\\' || it == '#' || it.isISOControl() }) return false
    val url = raw.toHttpUrlOrNull() ?: return false
    if (!raw.startsWith("${url.scheme}://", true) || url.username.isNotEmpty() || url.password.isNotEmpty()) return false
    val local = url.host == "localhost" || url.host == "::1" ||
        (url.host.matches(Regex("""127(\.\d{1,3}){3}""")) && url.host.split('.').all { it.toInt() <= 255 })
    if (!builtin && !url.isHttps && !local) return false
    val path = url.encodedPath.trimEnd('/').lowercase()
    return catalog || (url.query == null && listOf("/responses", "/models", "/chat/completions").none(path::endsWith))
}

internal data class ResponsesDraft(
    val original: ResponsesConnection,
    val value: ResponsesConnection = original,
    val key: String = "",
    val override: Boolean = original.maxInputTokens > 0 || original.maxOutputTokens > 0,
    val input: String = original.maxInputTokens.takeIf { it > 0 }?.toString().orEmpty(),
    val output: String = original.maxOutputTokens.takeIf { it > 0 }?.toString().orEmpty(),
) {
    val invalidLimits get() = override && listOf(input, output).any {
        it.isNotBlank() && it.toIntOrNull() !in 0..100_000_000
    }
    val create get() = original.id.isBlank()
    val cross get() = isCrossOriginCatalog(value.baseUrl.trim(), value.catalogUrl.trim())
    val sendKey get() = cross && value.catalogSendKey
    val catalogChanged get() = value.catalogUrl.trim() != original.catalogUrl || sendKey != original.catalogSendKey
    val preview get() = create || catalogChanged || key.isNotBlank()
    fun request() = if (preview) ProviderCatalogRequest(
        "third-party-responses", key.trim(), baseUrl = value.baseUrl.trim(),
        catalogUrl = value.catalogUrl.trim(), catalogSendKey = sendKey,
    ) else ProviderCatalogRequest(original.id)
    override fun toString() = "ResponsesDraft(${original.id})"
}

internal fun ResponsesDraft.connectionError(): String? = when {
    !validUrl(value.baseUrl.trim(), false) -> "根地址须为 HTTPS 或本机 HTTP，不含查询串或具体接口路径"
    !create && value.baseUrl != original.baseUrl -> "更换根地址请新建连接"
    value.catalogUrl.isNotBlank() && !validUrl(value.catalogUrl.trim(), true) -> "目录地址须为 HTTPS 或本机 HTTP"
    sendKey && catalogChanged && original.hasApiKey && key.isBlank() ->
        "向新的跨源目录发送密钥时须填写与旧密钥不同的新 API Key，或先停用以清空旧密钥"
    create && key.isBlank() -> "新建连接必须填写 API Key"
    key.trim().let { it.toByteArray().size > 16384 || it.any(Char::isWhitespace) } -> "请检查 API Key 的长度和空白字符"
    else -> null
}

internal fun validateResponsesDraft(draft: ResponsesDraft, existing: List<ResponsesConnection>): String? = with(draft) {
    val name = value.name.trim()
    connectionError() ?: when {
        name.isEmpty() || name.toByteArray().size > 128 || name.any(Char::isISOControl) -> "连接名称必填，最多 128 字节"
        existing.any { it.id != original.id && it.name.equals(name, true) } -> "连接名称已存在"
        !validModel(value.model.trim()) -> "模型 ID 必填，不能包含空白或超过 256 字节"
        invalidLimits ->
            "输入和输出上限须为 0–100,000,000 的整数"
        else -> null
    }
}

internal fun buildResponsesPatch(draft: ResponsesDraft) = with(draft) {
    val changed = create || value.model.trim() != original.model
    val fields = buildJsonObject {
        if (create) put("baseUrl", value.baseUrl.trim())
        if (create || value.name.trim() != original.name) put("name", value.name.trim())
        if (key.isNotBlank()) put("apiKey", key.trim())
        if (value.catalogUrl.trim() != original.catalogUrl) put("catalogUrl", value.catalogUrl.trim())
        if (catalogChanged) put("catalogSendKey", sendKey)
        if (changed) put("model", value.model.trim())
        if (changed || value.thinkingLevel != original.thinkingLevel) put("thinkingLevel", value.thinkingLevel)
        val maxInput = if (override) input.toLongOrNull() ?: 0L else 0L
        val maxOutput = if (override) output.toLongOrNull() ?: 0L else 0L
        if (maxInput != original.maxInputTokens) put("maxInputTokens", maxInput)
        if (maxOutput != original.maxOutputTokens) put("maxOutputTokens", maxOutput)
        if (value.hostedTools != original.hostedTools) putJsonArray("hostedTools") { value.hostedTools.forEach { add(it) } }
    }
    buildJsonObject {
        if (fields.isNotEmpty()) putJsonObject("thirdPartyResponses") {
            putJsonArray(if (create) "create" else "update") {
                addJsonObject {
                    if (!create) put("id", original.id)
                    fields.forEach { (k, v) -> put(k, v) }
                }
            }
        }
    }
}

internal fun connectionAction(id: String, action: String) = buildJsonObject {
    if (action == "default") put("defaultModel", id)
    else putJsonObject("thirdPartyResponses") {
        if (action == "remove") putJsonArray("remove") { add(id) }
        else putJsonArray("update") { addJsonObject { put("id", id); put("clearApiKey", true) } }
    }
}

internal fun subagentPatch(old: Map<String, SubagentModelSpec>, specs: Map<String, SubagentModelSpec>) = buildJsonObject {
    putJsonObject("subagentModels") {
        for ((role, spec) in specs) if (spec != old[role]) putJsonObject(role) {
            put("provider", spec.provider)
            put("model", spec.model)
            put("thinkingLevel", spec.thinkingLevel)
        }
    }
}
