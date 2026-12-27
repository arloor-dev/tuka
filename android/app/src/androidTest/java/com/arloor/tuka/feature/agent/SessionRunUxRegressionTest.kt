package com.arloor.tuka.feature.agent

import android.content.Context
import android.content.ContextWrapper
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.ViewModelStore
import androidx.test.platform.app.InstrumentationRegistry
import com.arloor.tuka.core.agent.*
import com.arloor.tuka.core.data.AppPreferences
import java.io.File
import java.util.UUID
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import okhttp3.OkHttpClient
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Rule
import org.junit.Test

/**
 * Real-device E2E UX regression suite covering sessionRunsV1 fixes:
 * - /run-stream SSE streaming & optimistic bubble dedup (no duplicate user events)
 * - No optimistic bubble flash when queueing onto a running session
 * - Lease-first beginEditQueuedItem -> save_edit with allowedActions verification
 * - Queue action errors survive subsequent refreshRunState() & dismiss cleanly
 * - Direct steerActiveRun() during active run -> streamed steered completion
 * - New side-chat first send keeps sideParent stable (no top-bar flash) & parent badge updates
 * - pending-sessions returns server-computed allowedActions
 */
class SessionRunUxRegressionTest {
    @get:Rule val rule = createComposeRule()

    @Test fun uxRegressionEndToEnd() {
        val args = InstrumentationRegistry.getArguments()
        assumeTrue("requires TestSessionRunNativeFixture", args.containsKey("runPort"))
        val port = requireNotNull(args.getString("runPort")).toInt()
        val ctx = object : ContextWrapper(InstrumentationRegistry.getInstrumentation().targetContext) {
            override fun getApplicationContext(): Context = this
            override fun getSharedPreferences(name: String, mode: Int) =
                baseContext.getSharedPreferences("ux_reg_${port}_$name", mode)
        }
        val handoff = File(ctx.filesDir, "queue-$port")
        val json = Json { ignoreUnknownKeys = true }
        val conf = json.parseToJsonElement(handoff.readText()).jsonObject
        handoff.delete()
        val store = TukaTargetStore(ctx, json)
        val target = store.upsertTarget(
            "ux-fixture",
            "http://127.0.0.1:$port",
            conf.getValue("token").jsonPrimitive.content,
        )
        val repo = AgentRepository(OkHttpClient(), json, store)
        val lifecycle = ViewModelStore()
        val factory = object : ViewModelProvider.Factory {
            @Suppress("UNCHECKED_CAST")
            override fun <T : ViewModel> create(modelClass: Class<T>): T =
                AgentViewModel(store, repo, AgentStreamKeepAlive(ctx), json, AppPreferences(ctx)) as T
        }
        val vm = rule.runOnIdle {
            ViewModelProvider(lifecycle, factory)[AgentViewModel::class.java].also { it.onForeground() }
        }
        fun await(label: String, timeoutMs: Long = 20000, predicate: (AgentUiState) -> Boolean) {
            try {
                rule.waitUntil(timeoutMs) { predicate(vm.uiState.value) }
            } catch (e: Throwable) {
                val ui = vm.uiState.value
                throw AssertionError(
                    "$label failed: conn=${ui.connectionState}, sid=${ui.activeSessionId}, " +
                        "sideParent=${ui.sideParent}, running=${ui.running}, submitting=${ui.isSubmitting}, " +
                        "queue=${ui.queuedMessages.size}, err=${ui.streamError}, " +
                        "active=${ui.runSnapshot?.active?.phase}, events=${ui.events.size}",
                    e,
                )
            }
        }
        try {
            await("capabilities") { it.capabilities?.features?.sessionRunsV1 == true }

            // TC-A3.6: pending-sessions exposes server-computed allowedActions.
            rule.runOnIdle { vm.reconcileOperations() }
            await("pending-sessions loaded") { it.uncreatedSessions.isNotEmpty() }
            val uncreatedItem = vm.uiState.value.uncreatedSessions.single().queue.single()
            assertEquals("recover me", uncreatedItem.input?.message)
            assertTrue("pending item must carry remove action", "remove" in uncreatedItem.allowedActions)

            // TC-A3.1: /run-stream SSE streaming & optimistic bubble dedup on idle session.
            rule.runOnIdle { vm.selectSession("chat") }
            await("select chat") { it.activeSessionId == "chat" && !it.conversationLoading }
            rule.runOnIdle { assertTrue(vm.send("stream-fast")) }
            await("stream-fast completed") { ui ->
                !ui.running && !ui.isSubmitting &&
                    ui.events.any { !it.isUser && it.parts.any { p -> p.text?.contains("chunk-1 chunk-2 done") == true } }
            }
            val userFastCount = vm.uiState.value.events.count { ev ->
                ev.isUser && ev.parts.any { p -> p.text == "stream-fast" }
            }
            assertEquals("optimistic user bubble must deduplicate to exactly 1", 1, userFastCount)
            assertTrue("no lingering local events", vm.uiState.value.events.none { it.local })

            // TC-A3.2: Queueing onto a running session must NOT flash a local bubble in timeline;
            // lease-first beginEditQueuedItem -> save_edit succeeds without conflict banner.
            rule.runOnIdle { assertTrue(vm.send("hold")) }
            await("hold running") { it.running && it.runSnapshot?.active?.phase == "running" }
            val activeSnap = requireNotNull(vm.uiState.value.runSnapshot)
            assertTrue("same-authority run must allow steer", activeSnap.active?.canSteer == true)
            assertTrue("allowedActions should include steer", "steer" in activeSnap.allowedActions)

            rule.runOnIdle {
                assertTrue(vm.send("queued-edit"))
                assertTrue(
                    "queueing during active run must not inject optimistic event into timeline",
                    vm.uiState.value.events.none { it.local },
                )
            }
            await("queued item visible") { it.queuedMessages.singleOrNull()?.text == "queued-edit" }
            val queuedSnap = requireNotNull(vm.uiState.value.runSnapshot).queue.single()
            assertTrue("queued item must advertise edit", "edit" in queuedSnap.allowedActions)
            assertTrue("queued item must advertise remove", "remove" in queuedSnap.allowedActions)

            rule.runOnIdle { vm.beginEditQueuedItem(queuedSnap.itemId) }
            await("edit lease acquired") { it.editingQueuedItemId == queuedSnap.itemId }
            rule.runOnIdle { vm.queueAction("save_edit", queuedSnap.itemId, "queued-edited") }
            await("edit saved") { ui ->
                ui.editingQueuedItemId == null &&
                    ui.queuedMessages.singleOrNull()?.text == "queued-edited"
            }
            assertNull("clean edit must not trigger conflict modal", vm.uiState.value.conflictingEdit)

            // TC-A3.3: Failed queue action error survives refreshRunState() & dismisses cleanly.
            rule.runOnIdle { vm.queueAction("remove", "non-existent-item-id") }
            await("action error persists after refresh") { !it.streamError.isNullOrBlank() }
            rule.runOnIdle { vm.refreshRunState() }
            runBlocking { delay(300) }
            assertFalse(
                "streamError must not be wiped by refreshRunState()",
                vm.uiState.value.streamError.isNullOrBlank(),
            )
            rule.runOnIdle { vm.dismissStreamError() }
            await("error dismissed") { it.streamError == null }

            // Clean up running "hold" + queued item before steer test.
            rule.runOnIdle { vm.stopGeneration() }
            await("hold stopped and paused") { !it.running && it.runSnapshot?.pauseReason == "stopped" }
            val pausedItemId = vm.uiState.value.queuedMessages.single().localId
            rule.runOnIdle { vm.queueAction("remove", pausedItemId) }
            await("queue cleared") { it.queuedMessages.isEmpty() }

            // TC-A3.4: Direct steerActiveRun() interrupts steer-hold and streams steered reply.
            rule.runOnIdle { assertTrue(vm.send("steer-hold")) }
            await("steer-hold running & steerable") { it.running && it.canSteer }
            rule.runOnIdle { vm.steerActiveRun("steer:pivot-now") }
            await("steered reply delivered") { ui ->
                !ui.running && ui.events.any { !it.isUser && it.parts.any { p -> p.text?.contains("steered:pivot-now") == true } }
            }

            // TC-A3.5: New side-chat first send preserves sideParent (never flashes null) & updates parent list.
            rule.runOnIdle {
                vm.sideAction("new", "chat")
                assertEquals("chat", vm.uiState.value.sideParent)
                assertTrue(vm.send("stream-fast"))
            }
            var observedSideParentNull = false
            rule.waitUntil(20000) {
                val ui = vm.uiState.value
                if (ui.sideParent == null) observedSideParentNull = true
                ui.activeSessionId != null && ui.activeSessionId != "chat" &&
                    !ui.running &&
                    ui.events.any { !it.isUser && it.parts.any { p -> p.text?.contains("chunk-1 chunk-2 done") == true } }
            }
            assertFalse("sideParent must never flash null during first side-chat send", observedSideParentNull)
            val sideId = requireNotNull(vm.uiState.value.activeSessionId)
            rule.runOnIdle { vm.sideAction("back", "chat") }
            await("back to parent with updated side list") { ui ->
                ui.activeSessionId == "chat" && ui.sideParent == null && ui.sides.any { it.id == sideId }
            }
            runBlocking {
                repo.deleteSession(sideId, target, repo.runState(target, sideId))
            }
        } finally {
            rule.runOnIdle { lifecycle.clear() }
            store.deleteTarget(target.id)
        }
    }
}
