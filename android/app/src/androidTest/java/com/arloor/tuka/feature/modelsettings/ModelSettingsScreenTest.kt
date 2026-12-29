package com.arloor.tuka.feature.modelsettings

import androidx.compose.runtime.*
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createComposeRule
import com.arloor.tuka.core.agent.*
import com.arloor.tuka.di.createAppJson
import com.arloor.tuka.ui.TukaTheme
import com.arloor.tuka.ui.rememberViewModel
import kotlinx.coroutines.flow.MutableStateFlow
import okhttp3.*
import okhttp3.ResponseBody.Companion.toResponseBody
import org.junit.Rule
import org.junit.Test

class ModelSettingsScreenTest {
    @get:Rule val rule = createComposeRule()

    private fun node(tag: String) = rule.onNodeWithTag("modelSettings.$tag", useUnmergedTree = true)
    private fun click(tag: String) = node(tag).performScrollTo().performClick()
    private fun show(dark: Boolean) {
        val target = TukaTarget("fixture", "Test", "https://fixture.invalid", "test".repeat(10))
        val client = OkHttpClient.Builder().addInterceptor { chain ->
            val request = chain.request()
            val body = when (request.url.encodedPath.substringAfter("/api/chat/")) {
                "capabilities" -> """{"permissions":{"editSettings":true,"manageOAuth":true}}"""
                "models" -> """{"defaultModel":"openai","models":[{"name":"openai","chatModel":{"id":"m","thinkingLevel":"high"}}]}"""
                "settings" -> """{"settings":{"revision":"r","defaultModel":"openai",
                    "openai":{"authMode":"chatgpt_oauth","oauthModel":"m"},
                    "openAiOAuth":{"connected":true,"planUsageGranted":true,
                    "accounts":[{"id":"a","email":"fixture@example.invalid","active":true,"planUsageGranted":true}]},
                    "opencode-go":{"hasApiKey":true},"subagentModels":{"browser":{"provider":"removed"}},
                    "thirdPartyResponses":[{"id":"responses-a","name":"Proxy","hasApiKey":true,"model":"m-1",
                    "baseUrl":"https://gateway.example/v1","catalogUrl":"https://catalog.example/models.json"}],
                    "webSearch":{"unified":true,"active":"openai","available":["openai","gemini"],"sources":[
                    {"id":"deepseek_native","enabled":true},{"id":"openai","enabled":true},
                    {"id":"gemini","enabled":true},{"id":"grok","enabled":true}]}}}"""
                "settings/opencode-go/usage" -> """{"rolling":0,"weekly":10,"monthly":90}"""
                "auth/openai/usage" -> """{"available":true,"matchedAccountId":"a","windows":[{"id":"primary","usedPercent":72}]}"""
                else -> (1..25).joinToString(",", """{"models":[""", "]}") {
                    """{"id":"m-$it","name":"Model $it","thinkingLevels":["low","high"],"defaultThinking":"low"}"""
                }
            }
            Response.Builder().request(request).protocol(Protocol.HTTP_1_1).code(200)
                .message("fixture").body(body.toResponseBody()).build()
        }.build()
        val repo = AgentRepository(client, createAppJson(), MutableStateFlow(TukaTargetState(listOf(target))))
        rule.setContent {
            TukaTheme(darkTheme = dark) {
                val vm = rememberViewModel { ModelSettingsViewModel(repo) }
                val state by vm.ui.collectAsState()
                var route by remember { mutableStateOf("hub") }
                val back = { route = "hub" }
                when (route.substringBefore('/')) {
                    "hub" -> ModelSettingsScreen(vm, state, {}, { route = it }, {})
                    "subagents" -> SubagentModelsScreen(vm, state, back)
                    "web_search" -> WebSearchSettingsScreen(vm, state, back)
                    "responses" -> ThirdPartyResponsesScreen(route.substringAfter('/'), vm, state, back)
                    else -> ProviderConfigScreen(route.substringAfter('/'), vm, state, back)
                }
            }
        }
        rule.waitUntil(5000) { rule.onAllNodesWithTag("modelSettings.defaultCard").fetchSemanticsNodes().isNotEmpty() }
    }

    @Test fun connectionSwitchesAreIndependentAndResetOnUndo() {
        show(false)
        click("responses.responses-a")
        node("responses.catalogSendKey").assertIsEnabled().assertIsOff()
        node("responses.override").assertIsEnabled().assertIsOff()
        node("responses.webSearch").assertIsEnabled().assertIsOff()
        click("responses.webSearch")
        node("responses.webSearch").assertIsOn()
        click("responses.override")
        node("responses.input").assertExists()
        node("responses.output").assertExists()
        node("responses.catalogSendKey").assertIsOff()
        click("responses.catalogSendKey")
        node("responses.catalogSendKey").assertIsOn()
        node("responses.override").assertIsOn()
        node("responses.webSearch").assertIsOn()
        node("undo").performClick()
        node("responses.catalogSendKey").assertIsOff()
        node("responses.override").assertIsOff()
        node("responses.input").assertDoesNotExist()
        node("responses.webSearch").assertIsOff()
    }

    @Test fun providerModesAndDiscard() {
        show(false)
        click("provider.openai")
        node("oauth.account.a").assertExists()
        click("mode.openai")
        node("apiKey").performTextInput("fixture")
        node("provider.openai.back").performClick()
        node("discard.confirm").performClick()
        click("provider.gemini")
        node("credentialsFile").assertExists()
        click("mode.googleAiStudio")
        node("save").assertIsNotEnabled()
        node("apiKey").performTextInput("fixture")
        node("save").assertIsEnabled()
        node("undo").performClick()
        node("credentialsFile").assertExists()
    }

    @Test fun catalogSearchResetsThinkingAndConnectionEditHidesSavedCatalog() {
        show(false)
        click("provider.openai")
        click("catalog.open")
        node("catalog.search").performTextInput("MODEL 25")
        node("catalog.m-25").performClick()
        node("model").assertTextContains("m-25")
        node("thinking.low").assertIsSelected()
        node("undo").performClick()
        node("provider.openai.back").performClick()
        click("provider.opencode-go")
        node("opencode.meter.2").assertExists()
        click("catalog.fetch")
        rule.waitUntil(5000) { rule.onAllNodesWithTag("modelSettings.catalog.open").fetchSemanticsNodes().isNotEmpty() }
        node("apiKey").performTextInput("fixture")
        node("catalog.open").assertDoesNotExist()
        node("opencode.usage").assertDoesNotExist()
    }

    @Test fun darkHubSheetsAndPolicies() {
        show(true)
        click("defaultCard")
        node("default.openai").performClick()
        click("idle.thresholds")
        node("idle.minutes").performTextReplacement("0")
        node("idle.apply").assertIsNotEnabled()
        node("idle.minutes").performTextReplacement("1440")
        node("idle.apply").assertIsEnabled().performClick()
        rule.waitUntil(5000) { rule.onAllNodesWithTag("modelSettings.saving").fetchSemanticsNodes().isEmpty() }
        click("webSearch")
        click("search.openai.enabled")
        rule.onNodeWithText("未保存 · 将生效：Gemini").assertExists()
        node("undo").performClick()
        node("webSearch.editor.back").performClick()
        click("subagents")
        click("browser.reset")
        node("undo").performClick()
        node("browser.reset").assertExists()
        node("subagents.editor.back").performClick()
        click("responses.add")
        click("responses.advanced")
        node("responses.catalogUrl").assertExists()
        click("responses.override")
        node("responses.input").assertExists()
    }
}
