package com.arloor.tuka.feature.agent

import android.content.Context
import android.content.ContextWrapper
import androidx.activity.ComponentActivity
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.test.platform.app.InstrumentationRegistry
import com.arloor.tuka.core.agent.*
import com.arloor.tuka.core.data.AppPreferences
import java.io.File
import java.util.UUID
import kotlinx.coroutines.*
import kotlinx.serialization.json.*
import okhttp3.OkHttpClient
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Rule
import org.junit.Test

/** The runner kills the isolated debug process at the accepted-but-unacknowledged barrier. */
class SessionRunProcessTest {
    @get:Rule val rule = createAndroidComposeRule<ComponentActivity>()

    @Test fun pendingReceipt() {
        val args = InstrumentationRegistry.getArguments()
        assumeTrue("requires isolated process runner", args.containsKey("processPhase"))
        val port = requireNotNull(args.getString("runPort")).toInt()
        val ctx = object : ContextWrapper(InstrumentationRegistry.getInstrumentation().targetContext) {
            override fun getApplicationContext(): Context = this
            override fun getSharedPreferences(name: String, mode: Int) = baseContext.getSharedPreferences("queue_process_${port}_$name", mode)
        }
        val json = Json { ignoreUnknownKeys = true }
        val store = TukaTargetStore(ctx, json)
        val prefs = AppPreferences(ctx)
        val repo = AgentRepository(OkHttpClient(), json, store)
        val barrier = File(ctx.filesDir, "accepted-$port")
        if (args.getString("processPhase") == "submit") {
            val handoff = File(ctx.filesDir, "queue-$port")
            val conf = json.parseToJsonElement(handoff.readText()).jsonObject
            handoff.delete()
            val target = store.upsertTarget("process-fixture", "http://127.0.0.1:$port", conf.getValue("token").jsonPrimitive.content)
            val caps = runBlocking { repo.getCapabilities(target) }
            val op = UUID.randomUUID().toString()
            runBlocking {
                val sid = repo.fork(target, "chat", 0, UUID.randomUUID().toString()).id
                repo.submitRun(target, sid, UUID.randomUUID().toString(), 0, "hold", null, null, null, false, null, emptyList(), emptyList())
                withContext(Dispatchers.IO) {
                    store.flushForSubmission()
                    prefs.trackOperation("${target.id}:${caps.instanceId}", op, true)
                }
                repo.submitRun(target, sid, op, 0, "after rotation", null, null, null, false, null, emptyList(), emptyList())
                withTimeout(10000) { while (repo.runState(target, sid).queue.size != 1) delay(100) }
                barrier.writeText(android.os.Process.myPid().toString())
                withTimeout(60000) { awaitCancellation() }
            }
        }
        val target = store.currentTarget()
        assertEquals("http://127.0.0.1:$port", target.baseUrl)
        assertNotEquals(barrier.readText().toInt(), android.os.Process.myPid())
        val scope = target.id + ":" + runBlocking { repo.getCapabilities(target) }.instanceId
        val op = prefs.pendingOperations(scope).single()
        val receipt = runBlocking { repo.lookupOperation(target, op) }
        assertEquals("queued", receipt.state)
        val sid = receipt.sessionId
        val factory = object : ViewModelProvider.Factory {
            @Suppress("UNCHECKED_CAST")
            override fun <T : ViewModel> create(modelClass: Class<T>): T =
                AgentViewModel(store, repo, AgentStreamKeepAlive(ctx), json, prefs) as T
        }
        fun current() = rule.runOnIdle { ViewModelProvider(rule.activity, factory)[AgentViewModel::class.java] }
        val vm = current()
        rule.waitUntil(15000) { vm.uiState.value.capabilities?.features?.sessionRunsV1 == true }
        rule.runOnIdle { vm.reconcileOperations(); vm.selectSession(sid) }
        rule.waitUntil(15000) { prefs.pendingOperations(scope).isEmpty() && !vm.uiState.value.conversationLoading }
        rule.runOnIdle {
            vm.refreshRunState()
            vm.composerMemory.drafts["chat"] = TextFieldState("parent draft")
            vm.composerMemory.drafts[sid] = TextFieldState("child draft")
        }
        rule.waitUntil(15000) { vm.uiState.value.queuedMessages.singleOrNull()?.text == "after rotation" }
        val id = vm.uiState.value.queuedMessages.single().localId
        rule.activityRule.scenario.recreate()
        assertSame(vm, current())
        val original = rule.activity.resources.configuration.orientation
        rule.activityRule.scenario.onActivity {
            it.requestedOrientation = if (original == android.content.res.Configuration.ORIENTATION_PORTRAIT)
                android.content.pm.ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE
            else android.content.pm.ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
        }
        rule.waitUntil(15000) { ctx.resources.configuration.orientation != original }
        rule.activityRule.scenario.onActivity { assertNotEquals(original, it.resources.configuration.orientation) }
        assertSame(vm, current())
        assertEquals("parent draft", vm.composerMemory.drafts["chat"]?.text.toString())
        assertEquals("child draft", vm.composerMemory.drafts[sid]?.text.toString())
        runBlocking {
            val snap = repo.runState(target, sid)
            assertEquals(id, snap.queue.single().itemId)
            repo.runAction(target, snap, "stop", null, null)
            withTimeout(15000) { while (repo.runState(target, sid).active != null) delay(100) }
            repo.deleteSession(sid, target, repo.runState(target, sid))
        }
        barrier.delete()
        store.deleteTarget(target.id)
    }
}
