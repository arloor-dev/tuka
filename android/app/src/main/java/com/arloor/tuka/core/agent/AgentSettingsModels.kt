package com.arloor.tuka.core.agent

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable

@Serializable
data class TukaCapabilitiesPermissions(
    val editSettings: Boolean = false,
    val manageOAuth: Boolean = false,
    val browseDirectories: Boolean = false,
    val restartEngine: Boolean = false,
)

@Serializable
data class TokenLimits(
    val inputTokenLimit: Long = 0,
    val outputTokenLimit: Long = 0,
    val contextWindow: Long = 0,
)

@Serializable
data class PublicSettings(
    val revision: String = "",
    val defaultModel: String = "",
    val useGoogleAiStudio: Boolean = false,
    val environmentOverrides: List<String> = emptyList(),
    val deepseek: ProviderView = ProviderView(),
    val openai: ProviderView = ProviderView(),
    val grok: ProviderView = ProviderView(),
    @SerialName("opencode-go") val opencodeGo: ProviderView = ProviderView(),
    val gemini: ProviderView = ProviderView(),
    val googleAiStudio: ProviderView = ProviderView(),
    val openAiOAuth: OpenAiOAuthStatus? = null,
    val thirdPartyResponses: List<ResponsesConnection> = emptyList(),
    val subagentModels: SubagentModelsConfig = SubagentModelsConfig(),
    val webSearch: SearchView = SearchView(),
    val context: ContextSettings = ContextSettings(),
)

@Serializable
data class ProviderView(
    val defaultModel: String = "",
    val oauthModel: String = "",
    val oauthDefaultModel: String = "",
    val oauthThinkingLevel: String = "",
    val oauthThinkingLevels: List<String> = emptyList(),
    val thinkingLevel: String = "",
    val thinkingLevels: List<String> = emptyList(),
    val authMode: String = "",
    val hasApiKey: Boolean = false,
    val apiKeyMasked: String = "",
    val baseUrl: String = "",
    val model: String = "",
    val project: String = "",
    val location: String = "",
    val credentialsFile: String = "",
    val maxInputTokens: Long = 0,
    val maxOutputTokens: Long = 0,
    val webSearchMode: String = "",
    val webSearchPriority: List<String> = emptyList(),
)

@Serializable
data class ResponsesConnection(
    val id: String = "",
    val name: String = "",
    val baseUrl: String = "",
    val catalogUrl: String = "",
    val catalogSendKey: Boolean = false,
    val model: String = "",
    val thinkingLevel: String = "auto",
    val hasApiKey: Boolean = false,
    val maxInputTokens: Long = 0,
    val maxOutputTokens: Long = 0,
    val hostedTools: List<String> = emptyList(),
)

@Serializable
data class SearchSource(val id: String, val enabled: Boolean)

@Serializable
data class SearchPolicy(val sources: List<SearchSource> = emptyList())

@Serializable
data class SearchView(
    val sources: List<SearchSource> = emptyList(),
    val active: String = "",
    val unified: Boolean = false,
    val available: List<String>? = null,
    val legacy: Map<String, SearchPolicy> = emptyMap(),
)

@Serializable
data class SubagentModelSpec(
    val provider: String = "",
    val model: String = "",
    val thinkingLevel: String = "",
)

@Serializable
data class SubagentModelsConfig(
    val coding: SubagentModelSpec = SubagentModelSpec(),
    val browser: SubagentModelSpec = SubagentModelSpec(),
    val computer: SubagentModelSpec = SubagentModelSpec(),
)

@Serializable
data class ContextSettings(
    val triggerRatio: Double = 0.0,
    val idleCompactionEnabled: Boolean = false,
    val idleCompactionMinutes: Int = 20,
    val idleCompactionMinTokens: Int = 85000,
)

@Serializable
data class OpenAiOAuthAccount(
    val id: String,
    val active: Boolean = false,
    val planUsageGranted: Boolean = false,
    val sub: String = "",
    val chatgptAccountId: String = "",
    val email: String = "",
    val name: String = "",
    val planType: String = "",
    val expiresAt: String = "",
    val needsReauth: Boolean = false,
    val lastError: String = "",
    val updatedAt: String = "",
)

@Serializable
data class OpenAiOAuthStatus(
    val connected: Boolean = false,
    val planUsageGranted: Boolean = false,
    val activeAccountId: String = "",
    val email: String = "",
    val name: String = "",
    val planType: String = "",
    val expiresAt: String = "",
    val needsReauth: Boolean = false,
    val pending: Boolean = false,
    val pendingMode: String = "",
    val pendingAccountId: String = "",
    val flowId: String = "",
    val flowExpiresAt: String = "",
    val lastError: String = "",
    val restartRequired: Boolean = false,
    val silent: Boolean = false,
    val accounts: List<OpenAiOAuthAccount> = emptyList(),
)

@Serializable
data class OpenCodeResets(val rolling: String = "", val weekly: String = "", val monthly: String = "")

@Serializable
data class OpenCodeUsageSnapshot(
    val rolling: Int,
    val weekly: Int,
    val monthly: Int,
    val resetsAt: OpenCodeResets = OpenCodeResets(),
)

@Serializable
data class CodexUsageWindow(
    val id: String = "",
    val usedPercent: Int = 0,
    val limitWindowSeconds: Long = 0,
    val resetAt: String = "",
)

@Serializable
data class CodexUsageCredits(
    val hasCredits: Boolean = false,
    val unlimited: Boolean = false,
    val balance: String = "",
)

@Serializable
data class CodexUsageSnapshot(
    val available: Boolean = false,
    val reason: String = "",
    val message: String = "",
    val source: String = "",
    val email: String = "",
    val name: String = "",
    val chatgptAccountId: String = "",
    val planType: String = "",
    val matchedAccountId: String = "",
    val allowed: Boolean = false,
    val limitReached: Boolean = false,
    val windows: List<CodexUsageWindow> = emptyList(),
    val credits: CodexUsageCredits? = null,
    val fetchedAt: String = "",
)

@Serializable
data class ProviderCatalogRequest(
    val provider: String,
    val apiKey: String = "",
    val preferCache: Boolean = false,
    val baseUrl: String = "",
    val catalogUrl: String = "",
    val catalogSendKey: Boolean = false,
) {
    override fun toString() = "ProviderCatalogRequest(provider=$provider)"
}

@Serializable
data class UpdateSettingsResponse(val settings: PublicSettings, val restartRequired: Boolean = false)

@Serializable
internal data class OAuthSwitchResponse(val status: OpenAiOAuthStatus)
