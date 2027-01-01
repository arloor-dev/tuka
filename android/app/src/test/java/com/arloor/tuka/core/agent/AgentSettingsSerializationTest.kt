package com.arloor.tuka.core.agent

import com.arloor.tuka.di.createAppJson
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.*
import org.junit.Assert.*
import org.junit.Test

class AgentSettingsSerializationTest {
    private val json = createAppJson()

    @Test fun publicSettingsPreservesWireNamesAndMissingFields() {
        val result = json.decodeFromString<UpdateSettingsResponse>("""{
            "restartRequired":true,"settings":{"revision":"r1","defaultModel":"opencode-go",
            "opencode-go":{"model":"flash","hasApiKey":true,"apiKeyMasked":"***"},
            "openai":{"authMode":"chatgpt_oauth","oauthModel":"gpt","oauthThinkingLevels":["low"]},
            "openAiOAuth":{"connected":true,"accounts":[{"id":"a","chatgptAccountId":"w","planUsageGranted":true}]},
            "googleAiStudio":{"model":"neon"},"useGoogleAiStudio":true,
            "thirdPartyResponses":[{"id":"responses-a","catalogSendKey":true,"hostedTools":["web_search"]}],
            "subagentModels":{"browser":{"provider":"gemini","thinkingLevel":"low"}},
            "webSearch":{"legacy":{"opencode-go":{"sources":[{"id":"openai","enabled":true}]}}},
            "environmentOverrides":["DUMMY"],"remoteAccess":{},"context":{"idleCompactionMinutes":32}}}""")
        val s = result.settings
        assertTrue(result.restartRequired)
        assertEquals("flash", s.opencodeGo.model)
        assertEquals("w", s.openAiOAuth!!.accounts.single().chatgptAccountId)
        assertTrue(s.useGoogleAiStudio)
        assertEquals("neon", s.googleAiStudio.model)
        assertEquals("web_search", s.thirdPartyResponses.single().hostedTools.single())
        assertEquals("gemini", s.subagentModels.browser.provider)
        assertEquals(SubagentModelSpec(), s.subagentModels.coding)
        assertEquals("openai", s.webSearch.legacy.getValue("opencode-go").sources.single().id)
        assertEquals(85000, s.context.idleCompactionMinTokens)
        val encoded = json.encodeToJsonElement(s).jsonObject
        assertEquals("flash", encoded.getValue("opencode-go").jsonObject.getValue("model").jsonPrimitive.content)
        assertEquals(PublicSettings(), json.decodeFromString<PublicSettings>("{}"))
    }

    @Test fun permissionsDefaultToNoManagement() {
        assertFalse(json.decodeFromString<TukaCapabilitiesResponse>("{}").permissions.editSettings)
        val caps = json.decodeFromString<TukaCapabilitiesResponse>("""{"permissions":{
            "editSettings":true,"manageOAuth":true,"browseDirectories":true,"restartEngine":true,"other":true}}""")
        assertEquals(TukaCapabilitiesPermissions(true, true, true, true), caps.permissions)
    }

    @Test fun headlessRelayKeepsDeviceBearerWithManagementPermissions() {
        val caps = json.decodeFromString<TukaCapabilitiesResponse>("""{
            "mode":"headless","features":{"instanceManagementV1":true,"weixin":true},
            "permissions":{"editSettings":true,"manageOAuth":true,"manageWeixin":true,
                "manageRemoteAccess":true,"browseDirectories":true,"shareLan":false,
                "rotateRemoteToken":false,"restartEngine":false}}""")
        assertEquals("headless", caps.mode)
        assertTrue(caps.permissions.editSettings && caps.permissions.manageOAuth)
        assertFalse(caps.permissions.restartEngine)
        val pin = "b".repeat(64)
        val parsed = requireNotNull(parseTukaConnectUri(
            "tuka://connect?name=server&pair=${"a".repeat(64)}&url=https%3A%2F%2Frelay.example%2Fi%2F$pin&v=3"
        ))
        val target = TukaTarget(name = "server", baseUrl = parsed.baseUrl, token = parsed.token)
        assertTrue(target.isRelayTarget)
        assertTrue(target.authorization(manager = true) == "Bearer ${parsed.token}")
    }

    @Test fun usageAndCatalog() {
        val code = json.decodeFromString<OpenCodeUsageSnapshot>("""{"rolling":12,"weekly":34,"monthly":18,
            "resetsAt":{"weekly":"2026-01-01T00:00:00Z"}}""")
        assertEquals(12, code.rolling)
        assertEquals("", code.resetsAt.monthly)
        assertEquals("2026-01-01T00:00:00Z", code.resetsAt.weekly)
        val codex = json.decodeFromString<CodexUsageSnapshot>("""{"available":true,"matchedAccountId":"a",
            "windows":[{"id":"primary","usedPercent":32,"limitWindowSeconds":18000}],
            "credits":{"unlimited":true,"balance":"2"}}""")
        assertEquals(32, codex.windows.single().usedPercent)
        assertTrue(codex.credits!!.unlimited)
        val option = json.decodeFromString<AgentModelOption>("""{"id":"m","aliases":["latest"],
            "tokenLimits":{"inputTokenLimit":15000,"contextWindow":50000}}""")
        assertEquals(listOf("latest"), option.aliases)
        assertEquals(50000L, option.tokenLimits.contextWindow)
        assertEquals(null, option.supportsImages)
        val request = ProviderCatalogRequest("third-party-responses", "fixture", catalogSendKey = true)
        assertFalse(request.toString().contains("fixture"))
        assertTrue(json.encodeToString(request).contains("\"catalogSendKey\":true"))
    }
}
