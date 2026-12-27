package com.arloor.tuka.feature.agent

import android.content.Context
import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.ViewModelStore
import com.arloor.tuka.core.data.AppPreferences
import android.content.ContextWrapper
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.test.platform.app.InstrumentationRegistry
import com.arloor.tuka.core.agent.*
import com.arloor.tuka.ui.TukaTheme
import java.io.File
import java.util.UUID
import kotlinx.coroutines.*
import kotlinx.serialization.json.*
import okhttp3.OkHttpClient
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.Assume.assumeTrue

class SessionRunNativeClientTest {
    @get:Rule val rule = createComposeRule()

    @Test fun sharedSideChat() {
        val args = InstrumentationRegistry.getArguments()
        assumeTrue("requires TestSessionRunNativeFixture", args.containsKey("runPort"))
        val port = requireNotNull(args.getString("runPort")).toInt()
        val ctx = object : ContextWrapper(InstrumentationRegistry.getInstrumentation().targetContext) {
            override fun getApplicationContext(): Context = this
            override fun getSharedPreferences(name: String, mode: Int) = baseContext.getSharedPreferences("queue_fixture_$name", mode)
        }
        val handoff = File(ctx.filesDir, "queue-$port")
        val json = Json { ignoreUnknownKeys = true }
        val conf = json.parseToJsonElement(handoff.readText()).jsonObject
        handoff.delete()
        assertEquals(port, conf.getValue("port").jsonPrimitive.int)
        val store = TukaTargetStore(ctx, json)
        val target = store.upsertTarget("queue-fixture", "http://127.0.0.1:$port", conf.getValue("token").jsonPrimitive.content)
        val repo = AgentRepository(OkHttpClient(), json, store)
        val state = mutableStateOf(AgentUiState())
        val events = java.util.concurrent.LinkedBlockingQueue<Triple<String,String,String>>()
        fun click(tag: String, action: String): Triple<String,String,String> {
            rule.onNodeWithTag(tag).performClick()
            return requireNotNull(events.poll(5, java.util.concurrent.TimeUnit.SECONDS)).also { assertEquals(action, it.first) }
        }
        fun op() = UUID.randomUUID().toString()
        try {
            val caps = runBlocking { repo.getCapabilities(target) }
            assertTrue(caps.features.sessionRunsV1 && caps.features.sideChatsV1)
            state.value = AgentUiState(activeTarget = target, activeSessionId = "chat", capabilities = caps)
            rule.setContent { TukaTheme { SessionControls(state.value, { a,b,c -> events.add(Triple(a,b,c)) }, { a,b -> events.add(Triple(a,b.orEmpty(),"")) }) } }
            click("agent.side.list", "list")
            val parent = click("agent.side.new", "new").second
            val forkOp = op()
            val side = runBlocking { repo.fork(target, parent, 0, forkOp) }
            val sid = side.id
            assertEquals(sid, runBlocking { repo.fork(target, parent, 0, forkOp) }.id)
            fun waitState(timeout: Long = 15000, predicate: (RunSnapshot) -> Boolean): RunSnapshot = runBlocking {
                withTimeout(timeout) {
                    var s = repo.runState(target, sid)
                    while (!predicate(s)) { delay(100); s = repo.runState(target, sid) }
                    s
                }
            }
            val second = op()
            runBlocking {
                for ((id,text) in listOf(op() to "hold", second to "queued")) {
                    repo.submitRun(target, sid, id, 0, text, null, null, null, false, null, emptyList(), emptyList())
                }
            }
            val first = waitState { it.active?.phase == "running" && it.queue.size == 1 }
            assertEquals(parent, first.parentSessionId)
            state.value = state.value.copy(activeSessionId = sid, sideParent = parent, runSnapshot = first)
            if (args.getString("desktop") == "yes") {
                File(ctx.filesDir, "ready-$port").writeText("ready")
                waitState(480000) { it.pauseReason == "manual" && it.queue.singleOrNull()?.input?.message == "edited" }
            } else {
                val action = click("agent.queue.pause", "pause").first
                runBlocking { repo.runAction(target, first, action, null, null) }
            }
            runBlocking { repo.runAction(target, first, "stop", null, null) }
            val paused = waitState { it.active == null && it.pauseReason.isNotEmpty() }
            assertEquals(1, paused.queue.size)
            val summary = runBlocking { repo.sideChats(target, parent) }.single()
            assertEquals(1, summary.queueDepth)
            assertEquals(paused.pauseReason, summary.pauseReason)
            state.value = state.value.copy(runSnapshot = paused)
            val resume = click("agent.queue.resume", "resume").first
            runBlocking { repo.runAction(target, paused, resume, null, null) }
            val done = waitState { it.active == null && it.queue.isEmpty() }
            assertTrue(done.revision > paused.revision)
            assertEquals("completed", runBlocking { repo.lookupOperation(target, second) }.state)
            assertEquals(parent, click("agent.side.back", "back").second)
            state.value = state.value.copy(activeSessionId = parent, sideParent = null, runSnapshot = null, sides = runBlocking { repo.sideChats(target, parent) })
            click("agent.side.list", "list")
            rule.onNodeWithTag("agent.side.$sid.rename").performClick()
            rule.onNodeWithTag("agent.side.title").performTextReplacement("renamed")
            val rename = click("agent.side.confirm", "rename")
            runBlocking { repo.renameSession(rename.second, rename.third, target) }
            assertEquals("renamed", runBlocking { repo.sideChats(target, parent) }.single().title)
            rule.onNodeWithTag("agent.side.$sid.delete").performClick()
            val delete = click("agent.side.confirm", "delete")
            runBlocking { repo.deleteSession(delete.second, target, done) }
            assertTrue(runBlocking { repo.sideChats(target, parent) }.isEmpty())

            // Exercise the production ViewModel separately from the tagged controls.
            // Discarding the store must not dispatch a second copy of a queued item.
            val factory = object : ViewModelProvider.Factory {
                @Suppress("UNCHECKED_CAST")
                override fun <T : ViewModel> create(modelClass: Class<T>): T =
                    AgentViewModel(store, repo, AgentStreamKeepAlive(ctx), json, AppPreferences(ctx)) as T
            }
            var lifecycle = ViewModelStore()
            fun create() = rule.runOnIdle {
                ViewModelProvider(lifecycle, factory)[AgentViewModel::class.java].also { it.onForeground() }
            }
            var vm = create()
            fun await(label: String, predicate: (AgentUiState) -> Boolean) {
                try { rule.waitUntil(15000) { predicate(vm.uiState.value) } }
                catch (e: Throwable) {
                    val ui = vm.uiState.value
                    throw AssertionError("$label: ${ui.connectionState}, loading=${ui.conversationLoading}, queue=${ui.queuedMessages.size}, active=${ui.runSnapshot?.active?.phase}", e)
                }
            }
            try {
                await("capability") { it.capabilities?.features?.sessionRunsV1 == true }
                rule.runOnIdle { vm.reconcileOperations() }
                await("pre-create queue") { it.uncreatedSessions.singleOrNull()?.pauseReason == "restart" }
                val pending = vm.uiState.value.uncreatedSessions.single()
                assertEquals("recover me", pending.queue.single().input?.message)
                rule.runOnIdle { vm.queueAction("resume", pending.queue.single().itemId) }
                await("resumed") { it.uncreatedSessions.isEmpty() }
                runBlocking { withTimeout(15000) {
                    while (repo.lookupOperation(target, "before-create").state != "completed") delay(100)
                    assertTrue(repo.lookupOperation(target, "before-create").sessionReady)
                } }
                rule.runOnIdle { vm.selectSession(parent) }
                await("parent") { it.activeSessionId == parent && !it.conversationLoading }
                rule.runOnIdle { vm.sideAction("new", parent); assertTrue(vm.send("hold")) }
                await("first send") { it.sideParent == parent && it.activeSessionId != null && !it.conversationLoading }
                val child = requireNotNull(vm.uiState.value.activeSessionId)
                rule.runOnIdle { vm.refreshRunState() }
                await("running") { it.runSnapshot?.active?.phase == "running" }
                rule.runOnIdle { assertTrue(vm.send("pending")) }
                await("queued") { it.queuedMessages.singleOrNull()?.text == "pending" }
                val item = vm.uiState.value.queuedMessages.single().localId
                rule.runOnIdle { vm.onBackground(); lifecycle.clear() }
                lifecycle = ViewModelStore()
                vm = create()
                await("reconnected") { it.capabilities?.features?.sessionRunsV1 == true }
                rule.runOnIdle { vm.reconcileOperations(); vm.selectSession(child) }
                await("reopen") { !it.conversationLoading && it.activeSessionId == child }
                rule.runOnIdle { vm.refreshRunState() }
                await("recovered") { it.sideParent == parent && it.queuedMessages.singleOrNull()?.localId == item }
                // Same fixture and sid through a distinct target. Target changes must detach UI state,
                // not send the previous target's pending input or inherit its queue projection.
                val alias = store.upsertTarget("isolated-alias", "http://localhost:$port", target.token)
                try {
                    await("target switch") { it.activeTarget.id == alias.id && it.activeSessionId == null && it.runSnapshot == null && it.queuedMessages.isEmpty() }
                    store.selectTarget(target.id)
                    await("return to original target") { it.activeTarget.id == target.id && it.capabilities?.features?.sessionRunsV1 == true }
                    rule.runOnIdle { vm.selectSession(child) }
                    await("target session loaded") { it.activeSessionId == child && !it.conversationLoading }
                    rule.runOnIdle { vm.refreshRunState() }
                    await("same queue after switch") { it.runSnapshot?.active != null && it.queuedMessages.singleOrNull()?.localId == item }
                } finally { store.deleteTarget(alias.id) }
                rule.runOnIdle { vm.stopGeneration() }
                runBlocking { withTimeout(15000) { while (repo.runState(target, child).active != null) delay(100) } }
                rule.runOnIdle { vm.refreshRunState() }
                await("paused") { it.runSnapshot?.pauseReason == "stopped" && it.queuedMessages.singleOrNull()?.localId == item }
                rule.runOnIdle { vm.sideAction("back", parent) }
                await("return") { it.activeSessionId == parent && it.sideParent == null && it.queuedMessages.isEmpty() }
                runBlocking { repo.deleteSession(child, target, repo.runState(target, child)) }
            } finally { rule.runOnIdle { lifecycle.clear() } }
        } finally { store.deleteTarget(target.id) }
    }
}
