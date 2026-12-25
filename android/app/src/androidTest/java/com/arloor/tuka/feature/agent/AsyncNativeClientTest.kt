package com.arloor.tuka.feature.agent

import android.content.Context
import android.content.ContextWrapper
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.remember
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.lifecycle.viewModelScope
import androidx.test.platform.app.InstrumentationRegistry
import com.arloor.tuka.core.agent.*
import com.arloor.tuka.core.data.AppPreferences
import com.arloor.tuka.ui.TukaTheme
import kotlinx.coroutines.cancel
import kotlinx.serialization.json.Json
import okhttp3.OkHttpClient
import org.junit.Assume.assumeTrue
import org.junit.Rule
import org.junit.Test

class AsyncNativeClientTest {
    @get:Rule val rule = createComposeRule()

    @Test fun openStreamsAndStopDesktopTask() {
        val port = InstrumentationRegistry.getArguments().getString("asyncPort")?.toIntOrNull()
        assumeTrue("requires TestAsyncNativeClientFixture", port != null && port in 1..65535)
        val ctx = object : ContextWrapper(InstrumentationRegistry.getInstrumentation().targetContext) {
            override fun getApplicationContext(): Context = this
            override fun getSharedPreferences(name: String, mode: Int) = baseContext.getSharedPreferences("async_fixture_$name", mode)
        }
        val json = Json { ignoreUnknownKeys = true }
        val store = TukaTargetStore(ctx, json)
        val target = store.upsertTarget("fixture", "http://127.0.0.1:$port", "q".repeat(32))
        val vm = AgentViewModel(store, AgentRepository(OkHttpClient(), json, store), AgentStreamKeepAlive(ctx), json, AppPreferences(ctx))
        fun waitText(text: String) { rule.waitUntil(25_000) { rule.onAllNodesWithText(text, substring = true).fetchSemanticsNodes().isNotEmpty() } }
        try {
            rule.setContent { TukaTheme { AsyncTaskCards(vm, target, "chat", remember { mutableStateMapOf() }) {} } }
            waitText("shell ·")
            rule.onNodeWithText("shell ·", substring = true).performClick()
            waitText("READY-native")
            rule.onNodeWithText("查看 stderr").performClick()
            waitText("fixture-stderr")
            rule.onNodeWithText("后台任务 ·", substring = true).performClick()
            rule.onNodeWithText("停止").performClick()
            waitText("已取消")
            rule.onNodeWithText("停止").assertDoesNotExist()
        } finally { vm.viewModelScope.cancel(); store.deleteTarget(target.id) }
    }
}
