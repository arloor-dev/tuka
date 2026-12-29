package com.arloor.tuka.feature.modelsettings

import com.arloor.tuka.core.agent.*
import kotlinx.serialization.json.*
import org.junit.Assert.*
import org.junit.Test

class ModelSettingsLogicTest {
    @Test fun providerSpecificLevels() {
        val standard = listOf("low", "medium", "high")
        assertEquals(listOf("high"), inferThinkingLevels("openai", "gpt-5-pro"))
        assertEquals(listOf("off") + standard, inferThinkingLevels("openai", "GPT-5.1"))
        assertEquals(standard + "xhigh", inferThinkingLevels("openaiOAuth", "gpt-6-codex"))
        assertEquals(listOf("medium","high","xhigh"), inferThinkingLevels("openai", "gpt-6-pro"))
        assertEquals(listOf("off") + standard + "xhigh", inferThinkingLevels("openai", "gpt-6.2-sol"))
        assertEquals(listOf("low","high","max"), inferThinkingLevels("opencode-go", "deepseek-v4.1-flash"))
        assertTrue(inferThinkingLevels("opencode-go", "unknown").isEmpty())
        assertEquals(listOf("low","high"), inferThinkingLevels("deepseek", "deepseek-flash"))
        assertEquals(standard + "xhigh", inferThinkingLevels("grok", "grok-4.7"))
        assertEquals(listOf("off","low","medium"), inferThinkingLevels("grok", "grok-4.3"))
        assertEquals(standard + "xhigh", inferThinkingLevels("googleAiStudio", "gemini-4-neon"))
        assertEquals(listOf("minimal") + standard, inferThinkingLevels("gemini", "gemini-3-flash"))
        assertEquals(standard, inferThinkingLevels("gemini", "gemini-3.8-flash"))
        assertTrue(inferThinkingLevels("gemini", "gemini-2.0").isEmpty())
    }

    @Test fun legacyOpenAiAndModePatches() {
        val s = PublicSettings(openai = ProviderView(authMode = "chatgpt_oauth", model = "legacy", oauthModel = "legacy",
            thinkingLevel = "high", oauthThinkingLevel = "high"))
        val api = s.provider("openai")
        assertEquals("", api.model)
        assertEquals("", api.thinkingLevel)
        assertEquals("legacy", s.provider("openaiOAuth").model)
        assertEquals(Json.parseToJsonElement("""{"openai":{"authMode":"api_key"}}"""),
            buildProviderPatch(s, ProviderDraft("openai", api)))
        val oauth = ProviderDraft("openaiOAuth", s.provider("openaiOAuth"))
        assertTrue(buildProviderPatch(s, oauth).isEmpty())
        assertEquals(Json.parseToJsonElement("""{"openai":{"oauthModel":"o","oauthThinkingLevel":"low"}}"""),
            buildProviderPatch(s, oauth.copy(value = oauth.value.copy(model = "o", thinkingLevel = "low"))))
        val studio = ProviderDraft("googleAiStudio", ProviderView())
        assertNotNull(validateProvider(s, studio))
        assertNull(validateProvider(s, studio.copy(key = "new")))
        assertEquals(Json.parseToJsonElement("""{"useGoogleAiStudio":true,"googleAiStudio":{"apiKey":"new"}}"""),
            buildProviderPatch(s, studio.copy(key = "new")))
    }

    @Test fun remoteBaseChangesAndMinimalSecretPatch() {
        val old = ProviderView(hasApiKey = true, baseUrl = "https://one", model = "grok-4.6", thinkingLevel = "low")
        val s = PublicSettings(grok = old)
        val draft = ProviderDraft("grok", old.copy(baseUrl = "https://two"))
        assertNotNull(validateRemoteBaseUrlEdit(old, draft))
        assertNull(validateRemoteBaseUrlEdit(old, draft.copy(clear = true)))
        assertNull(validateRemoteBaseUrlEdit(old, draft.copy(key = "new")))
        assertNull(validateRemoteBaseUrlEdit(old, draft.copy(value = old.copy(baseUrl = "https://one/"))))
        assertEquals(Json.parseToJsonElement("""{"grok":{"baseUrl":"https://two","clearApiKey":true}}"""),
            buildProviderPatch(s, draft.copy(clear = true)))
        val vertex = old.copy(credentialsFile = "/host/service.json")
        assertNotNull(validateRemoteBaseUrlEdit(vertex, ProviderDraft("gemini", vertex.copy(baseUrl = "https://two"), "new")))
    }

    private val connection = ResponsesConnection("responses-a", "Proxy", "https://gateway.example/v1",
        model = "m", hasApiKey = true, maxInputTokens = 10)

    @Test fun catalogOriginsAndRemoteTrust() {
        val url = connection.baseUrl
        assertFalse(isCrossOriginCatalog(url, "https://GATEWAY.example:443/models?x=1"))
        assertFalse(isCrossOriginCatalog(url, ""))
        for (catalog in listOf("https://gateway.example:8443", "https://cdn.example", "http://gateway.example")) {
            assertTrue(isCrossOriginCatalog(url, catalog))
        }
        val draft = ResponsesDraft(connection, connection.copy(catalogUrl = "https://cdn.example", catalogSendKey = true))
        assertNotNull(draft.connectionError())
        assertNull(draft.copy(key = "new").connectionError())
        assertNull(ResponsesDraft(draft.value).connectionError())
        assertEquals("third-party-responses", draft.request().provider)
        assertEquals(connection.id, ResponsesDraft(connection).request().provider)
        val changed = draft.value.copy(catalogUrl = "https://cdn.example/path")
        assertNotNull(ResponsesDraft(draft.value, changed).connectionError())
    }

    @Test fun responsesValidationAndMinimalDiff() {
        val original = ResponsesDraft(connection)
        assertTrue(buildResponsesPatch(original).isEmpty())
        assertEquals(Json.parseToJsonElement("""{"thirdPartyResponses":{"update":[{"id":"responses-a","maxInputTokens":0}]}}"""),
            buildResponsesPatch(original.copy(override = false)))
        val new = ResponsesDraft(ResponsesConnection(), connection.copy(id = "", name = "other", hasApiKey = false), "new")
        assertNull(validateResponsesDraft(new, listOf(connection)))
        assertNotNull(validateResponsesDraft(new.copy(value = new.value.copy(name = "PROXY")), listOf(connection)))
        assertNotNull(validateResponsesDraft(new.copy(key = ""), emptyList()))
        assertNotNull(validateResponsesDraft(new.copy(override = true, input = "100000001"), emptyList()))
        assertNull(validateResponsesDraft(new.copy(override = true, input = "100000000", output = "0"), emptyList()))
        assertNotNull(validateResponsesDraft(new.copy(value = new.value.copy(model = "a b")), emptyList()))
        assertEquals(Json.parseToJsonElement("""{"thirdPartyResponses":{"create":[{"name":"other",
            "apiKey":"new","baseUrl":"https://gateway.example/v1","model":"m","thinkingLevel":"auto"}]}}"""), buildResponsesPatch(new))
        for (url in listOf("http://wan.example", "https://x/models/", "https://x/v1/RESPONSES", "https://x/chat/completions",
            "https://x/?q=1", "https://x/#", "https://a:b@x", "http://127.2.3.999")) {
            assertNotNull(url, new.copy(value = new.value.copy(baseUrl = url)).connectionError())
        }
        for (url in listOf("http://localhost:8000", "http://127.0.0.2", "http://[::1]")) {
            assertNull(url, new.copy(value = new.value.copy(baseUrl = url)).connectionError())
        }
        assertEquals(Json.parseToJsonElement("""{"thirdPartyResponses":{"remove":["a"]}}"""), connectionAction("a","remove"))
        assertEquals(Json.parseToJsonElement("""{"thirdPartyResponses":{"update":[{"id":"a","clearApiKey":true}]}}"""), connectionAction("a","disable"))
    }

    @Test fun accountMatchingRespectsIdentityAndPrefersActiveDuplicates() {
        val accounts = listOf(OpenAiOAuthAccount("a", chatgptAccountId = "WS", email = "e", name = "N"),
            OpenAiOAuthAccount("b", active = true, email = "E", name = "n"), OpenAiOAuthAccount("c", name = "other"))
        val snapshot = CodexUsageSnapshot(matchedAccountId = " c ", chatgptAccountId = "ws", email = "e", name = "N")
        assertEquals("c", matchCodexUsageAccount(snapshot, accounts))
        assertEquals("a", matchCodexUsageAccount(snapshot.copy(matchedAccountId = "unknown"), accounts))
        assertEquals("b", matchCodexUsageAccount(CodexUsageSnapshot(email = " e "), accounts))
        assertEquals("b", matchCodexUsageAccount(CodexUsageSnapshot(name = "N"), accounts))
        assertNull(matchCodexUsageAccount(CodexUsageSnapshot(email = "wrong", name = "N"), accounts))
        assertEquals("c", matchCodexUsageAccount(CodexUsageSnapshot(email = "wrong", name = "Other"), accounts))
        assertNull(matchCodexUsageAccount(CodexUsageSnapshot(), accounts))
    }

    @Test fun usageFormattingAndThrottle() {
        assertEquals("24 小时", formatCodexWindowTitle(86400, "primary"))
        assertEquals("7 天", formatCodexWindowTitle(604800, "secondary"))
        assertEquals("次级窗口", formatCodexWindowTitle(0, "secondary"))
        assertEquals("90 分钟", formatCodexWindowTitle(5400, ""))
        assertEquals("即将重置", formatResetCountdown(59, 0))
        assertEquals("3 小时 12 分后重置", formatResetCountdown(11520, 0))
        assertEquals("2 天 1 小时后重置", formatResetCountdown(49 * 3600, 0))
        assertEquals(60L, resetSeconds("1970-01-01T08:01:00.000+08:00"))
        assertEquals(60L, resetSeconds("1970-01-01T00:01:00Z"))
        val usage = Usage<Int>(lastAttempt = 0, error = "failed")
        assertFalse(usage.canRefresh(29999, 30000))
        assertTrue(usage.canRefresh(30000, 30000))
        assertFalse(usage.canRefresh(299999, 300000))
        assertTrue(usage.canRefresh(2, 0))
        assertFalse(usage.copy(loading = true).canRefresh(2, 0))
    }

    @Test fun aliasesLimitsAndRoleFallbacks() {
        val opt = AgentModelOption("m-1", "M_1", listOf("high"), supportsImages = false, aliases = listOf("latest"))
        val catalog = AgentProviderCatalogResponse(listOf(opt))
        assertEquals(opt.id, opt.displayTitle())
        assertEquals(opt, catalog.option("latest"))
        assertEquals("400K", formatContextLabel(TokenLimits(1000, 0, 400000)))
        assertTrue(formatModelTokenLimits(TokenLimits(1000)).contains("最大输入 1,000"))
        val spec = SubagentModelSpec("grok", "latest", "high")
        val c = Connection("grok", "Grok", "grok", true, "m", "low", listOf("low"))
        assertEquals(listOf("high"), resolveLevelsForSpec(c, opt))
        assertNotNull(roleWarning("browser", spec, c, catalog))
        assertNull(roleWarning("coding", spec, c, catalog))
        assertNotNull(roleWarning("computer", spec, null, null))
        assertNull(roleWarning("computer", spec, c, null))
        val patch = subagentPatch(mapOf("coding" to spec), mapOf("coding" to SubagentModelSpec()))
        assertEquals("", patch["subagentModels"]!!.jsonObject["coding"]!!.jsonObject["provider"]!!.jsonPrimitive.content)
    }
}
