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
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.Json
import okhttp3.OkHttpClient
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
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
            val phase = InstrumentationRegistry.getArguments().getString("asyncPhase")
            if (phase != null) {
                val settled = phase == "settled"
                assertTrue(settled || phase == "waiting")
                val tasks = runBlocking { vm.readTasks(target, "chat") }
                assertEquals(3, tasks.size)
                assertEquals(3, tasks.map { it.taskId }.distinct().size)
                assertEquals(1, tasks.map { it.invocationId }.distinct().size)
                assertTrue(tasks.all { it.sessionId == "chat" && it.invocationId.isNotEmpty() })
                val byCall = tasks.associateBy { it.callId }
                for (id in listOf("sibling-a", "sibling-b")) {
                    assertEquals("succeeded", byCall.getValue(id).status)
                    assertTrue(byCall.getValue(id).finishedAt != null)
                }
                val remaining = byCall.getValue("call-1")
                assertEquals(if (settled) "cancelled" else "running", remaining.status)
                assertEquals(settled, remaining.finishedAt != null)
                assertEquals(byCall, runBlocking { vm.readTasks(target, "chat") }.associateBy { it.callId })
                if (settled) return
            }
            rule.setContent { TukaTheme { AsyncTaskCards(vm, target, "chat", remember { mutableStateMapOf() }, showShots = {}) } }
            waitText("后台任务进行中")
            rule.onNodeWithTag("agent.asyncTasks.banner").performClick()
            waitText("READY-native")
            rule.onNodeWithTag("agent.asyncTasks.stream.stderr").performClick()
            waitText("fixture-stderr")
            rule.onNodeWithText("停止").assertDoesNotExist()
        } finally { vm.viewModelScope.cancel(); store.deleteTarget(target.id) }
    }
}
