package com.arloor.tuka.feature.modelsettings

import com.arloor.tuka.core.agent.*
import java.text.SimpleDateFormat
import java.util.Locale

internal val builtinIds = listOf("openai", "deepseek", "opencode-go", "gemini", "grok")
internal val roles = linkedMapOf("coding" to "编码", "browser" to "浏览器", "computer" to "桌面操控")
internal fun SubagentModelsConfig.specs() = mapOf("coding" to coding, "browser" to browser, "computer" to computer)

internal fun PublicSettings.source(id: String) = when {
    id == "openai" && openai.authMode == "chatgpt_oauth" -> "openaiOAuth"
    id == "gemini" && useGoogleAiStudio -> "googleAiStudio"
    else -> id
}

internal fun PublicSettings.provider(source: String) = when (source) {
    "deepseek" -> deepseek
    "opencode-go" -> opencodeGo
    "grok" -> grok
    "gemini" -> gemini
    "googleAiStudio" -> googleAiStudio
    "openaiOAuth" -> openai.copy(
        model = openai.oauthModel, defaultModel = openai.oauthDefaultModel,
        thinkingLevel = openai.oauthThinkingLevel, thinkingLevels = openai.oauthThinkingLevels,
        hasApiKey = false, baseUrl = "", apiKeyMasked = "",
    )
    "openai" -> if (openai.authMode == "chatgpt_oauth" && !openai.hasApiKey && openai.baseUrl.isEmpty() &&
        openai.oauthModel.isNotEmpty() && openai.oauthModel == openai.model
    ) openai.copy(model = "", thinkingLevel = "") else openai
    else -> ProviderView()
}

internal fun ProviderView.recommended(source: String) = defaultModel.ifBlank {
    when (source) {
        "openai" -> "gpt-5.6-terra"
        "openaiOAuth" -> "gpt-6.2-sol"
        "deepseek" -> "deepseek-flash"
        "opencode-go" -> "deepseek-v4.1-flash"
        "grok" -> "grok-4.6"
        else -> "gemini-4-hydrogen"
    }
}

internal data class Connection(
    val id: String, val name: String, val source: String, val configured: Boolean,
    val model: String, val level: String, val levels: List<String>,
) {
    val mode get() = when (source) {
        "openaiOAuth" -> "ChatGPT OAuth"
        "googleAiStudio" -> "Google AI Studio"
        "gemini" -> "Vertex AI"
        else -> "API Key"
    }
}

internal fun PublicSettings.connections(runtime: AgentSettings): List<Connection> = builtinIds.map { id ->
    val source = source(id)
    val view = provider(source)
    val live = runtime.chatModelFor(id)?.takeIf { it.catalogProvider.isBlank() || it.catalogProvider == source }
    val configured = live != null || when (source) {
        "openaiOAuth" -> openAiOAuth?.let { it.connected && it.planUsageGranted && !it.needsReauth } == true
        "gemini" -> view.hasApiKey || listOf(view.project, view.credentialsFile, view.baseUrl).any(String::isNotBlank)
        else -> view.hasApiKey
    }
    Connection(id, agentModelLabel(id), source, configured,
        live?.id ?: view.model.ifBlank { view.recommended(source) },
        live?.thinkingLevel ?: view.thinkingLevel, live?.thinkingLevels?.takeIf { it.isNotEmpty() } ?: view.thinkingLevels)
} + thirdPartyResponses.map {
    Connection(it.id, it.name, it.id, it.hasApiKey, it.model, it.thinkingLevel, emptyList())
}

internal fun AgentProviderCatalogResponse.option(id: String) =
    models.find { it.id == id } ?: models.find { id in it.aliases }

internal fun thinkingLevelLabel(level: String) = if (level == "auto") "模型默认" else agentThinkingLevelLabel(level)

internal fun inferThinkingLevels(source: String, model: String): List<String> {
    val id = model.lowercase()
    val standard = listOf("low", "medium", "high")
    val lowHigh = listOf("low", "high")
    return when (source) {
        "deepseek" -> lowHigh
        "openai", "openaiOAuth" -> when {
            id.startsWith("gpt-5-pro") -> listOf("high")
            id.startsWith("gpt-5.1") -> listOf("off") + standard
            id.startsWith("gpt-5.") || id.startsWith("gpt-6") -> when {
                "-pro" in id -> listOf("medium", "high", "xhigh")
                "-codex" in id -> standard + "xhigh"
                else -> listOf("off") + standard + "xhigh"
            }
            id.startsWith("gpt-5") -> listOf("minimal") + standard
            else -> standard
        }
        "opencode-go" -> if (id == "deepseek-v4.1-flash") lowHigh + "max" else emptyList()
        "grok" -> when {
            id.startsWith("grok-4.3") -> listOf("off", "low", "medium")
            id.startsWith("grok-4.6") || id.startsWith("grok-4.7") -> standard + "xhigh"
            id.startsWith("grok-3-mini") -> lowHigh
            else -> standard
        }
        "gemini", "googleAiStudio" -> when {
            "gemini-4-hydrogen" in id || "gemini-4-neon" in id -> standard + "xhigh"
            "gemini-3-pro" in id -> lowHigh
            "gemini-3" in id && "flash" in id && "gemini-3.8" !in id -> listOf("minimal") + standard
            "gemini-2.5-flash" in id -> listOf("off") + standard
            "gemini-2.0" in id -> emptyList()
            else -> standard
        }
        else -> standard
    }
}

internal fun resolveLevelsForSpec(connection: Connection, option: AgentModelOption?): List<String> {
    if (!option?.thinkingLevels.isNullOrEmpty()) return option.thinkingLevels
    return connection.levels.ifEmpty {
        when (connection.id) {
            "deepseek", "grok" -> listOf("low", "high")
            "gemini" -> listOf("low", "medium", "high")
            else -> listOf("minimal", "low", "medium", "high", "xhigh")
        }
    }
}

internal fun roleWarning(role: String, spec: SubagentModelSpec, connection: Connection?, catalog: AgentProviderCatalogResponse?): String? =
    when {
        spec.provider.isBlank() -> null
        connection?.configured != true -> "连接未配置或已移除，已回退为跟随当前对话"
        role != "coding" && catalog?.option(spec.model.ifBlank { connection.model })?.supportsImages == false ->
            "当前所选模型不支持图片输入，可能影响页面或屏幕识别"
        else -> null
    }

internal fun formatContextLabel(limits: TokenLimits) = maxOf(limits.contextWindow, limits.inputTokenLimit)
    .takeIf { it > 0 }?.let { "${it / 1000}K" }

internal fun AgentModelOption.displayTitle(): String {
    fun normalize(s: String) = s.lowercase().filterNot { it.isWhitespace() || it == '-' || it == '_' }
    return if (name.isBlank() || normalize(name) == normalize(id)) id else name.trim()
}

internal fun formatModelTokenLimits(limits: TokenLimits): String {
    val parts = listOf("共享上下文" to limits.contextWindow, "最大输入" to limits.inputTokenLimit,
        "最大输出" to limits.outputTokenLimit).filter { it.second > 0 }
    return if (parts.isEmpty()) "模型未声明 token 上限" else parts.joinToString(" · ", "模型上限（tokens） ") {
        "${it.first} ${String.format(Locale.US, "%,d", it.second)}"
    }
}

internal fun matchCodexUsageAccount(snapshot: CodexUsageSnapshot, accounts: List<OpenAiOAuthAccount>): String? {
    fun String.matches(value: String) = isNotBlank() && trim().equals(value.trim(), ignoreCase = true)
    accounts.find { it.id.isNotBlank() && it.id == snapshot.matchedAccountId.trim() }?.let { return it.id }
    accounts.find { it.chatgptAccountId.matches(snapshot.chatgptAccountId) }?.let { return it.id }
    val byEmail = accounts.filter { it.email.matches(snapshot.email) }
    val matches = byEmail.ifEmpty {
        accounts.filter { (snapshot.email.isBlank() || it.email.isBlank()) && it.name.matches(snapshot.name) }
    }
    return (matches.find { it.active } ?: matches.firstOrNull())?.id
}

internal fun formatCodexWindowTitle(seconds: Long, id: String) = when {
    seconds <= 0 -> if (id == "secondary") "次级窗口" else "当前窗口"
    seconds > 86400 && seconds % 86400 == 0L -> "${seconds / 86400} 天"
    seconds % 3600 == 0L -> "${seconds / 3600} 小时"
    seconds % 60 == 0L -> "${seconds / 60} 分钟"
    else -> "${(seconds + 1800) / 3600} 小时"
}

internal fun resetSeconds(value: String): Long? {
    if (value.isBlank()) return null
    val normalized = value.replace(Regex("""\.\d+(?=Z|[+-])"""), "")
    return runCatching { SimpleDateFormat("yyyy-MM-dd'T'HH:mm:ssXXX", Locale.US).parse(normalized)?.time?.div(1000) }.getOrNull()
}

internal fun formatResetCountdown(reset: Long, now: Long): String {
    val minutes = (reset - now) / 60
    val hours = minutes / 60
    return when {
        hours >= 24 -> "${hours / 24} 天" + if (hours % 24 > 0) " ${hours % 24} 小时后重置" else "后重置"
        hours > 0 -> "$hours 小时" + if (minutes % 60 > 0) " ${minutes % 60} 分后重置" else "后重置"
        minutes > 0 -> "$minutes 分钟后重置"
        else -> "即将重置"
    }
}

internal fun formatCompactResetCountdown(reset: Long, now: Long): String {
    val minutes = (reset - now) / 60
    val hours = minutes / 60
    return when {
        hours >= 24 -> "${hours / 24}天" + if (hours % 24 > 0) "${hours % 24}h后重置" else "后重置"
        hours > 0 -> "${hours}h" + if (minutes % 60 > 0) "${minutes % 60}m后重置" else "后重置"
        minutes > 0 -> "${minutes}分后重置"
        else -> "即将重置"
    }
}
