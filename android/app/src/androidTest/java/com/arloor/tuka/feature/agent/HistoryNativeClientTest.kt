package com.arloor.tuka.feature.agent

import android.content.Context
import android.content.ContextWrapper
import androidx.test.platform.app.InstrumentationRegistry
import com.arloor.tuka.core.agent.AgentChatModel
import com.arloor.tuka.core.agent.AgentRepository
import com.arloor.tuka.core.agent.AgentStreamPacket
import com.arloor.tuka.core.agent.TukaTargetStore
import com.arloor.tuka.core.network.ApiException
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.Json
import okhttp3.OkHttpClient
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Test

class HistoryNativeClientTest {
    @Test
    fun replayAcrossModelSwitchCompactAndRollback() {
        val args = InstrumentationRegistry.getArguments()
        val port = args.getString("historyPort")?.toIntOrNull()
        // The native daemon uses the production summarizer, including its continuation header.
        // The in-process fixture supplies an already formatted checkpoint.
        val checkpoint = args.getString("historyCheckpointBase64")?.let {
            android.util.Base64.decode(it, android.util.Base64.DEFAULT).decodeToString()
        } ?: "fixture stored checkpoint"
        assumeTrue("requires TestHarnessNativeHistoryFixture", port != null && port in 1..65535)
        val ctx = object : ContextWrapper(InstrumentationRegistry.getInstrumentation().targetContext) {
            override fun getApplicationContext(): Context = this
            override fun getSharedPreferences(name: String, mode: Int) =
                baseContext.getSharedPreferences("history_fixture_$name", mode)
        }
        val json = Json { ignoreUnknownKeys = true }
        val store = TukaTargetStore(ctx, json)
        val target = store.upsertTarget("fixture", "http://127.0.0.1:$port", "q".repeat(32))
        val repo = AgentRepository(OkHttpClient(), json, store)
        suspend fun turn(id: String?, prompt: String, answer: String, model: AgentChatModel? = null): String {
            val packets = repo.streamMessage(id, prompt, model = "openai", chatModel = model).toList()
            assertTrue(packets.none { it is AgentStreamPacket.Failure })
            val session = packets.filterIsInstance<AgentStreamPacket.Session>().single()
            assertEquals(id == null, session.isNew)
            if (id != null) assertEquals(id, session.sessionId)
            assertTrue(packets.filterIsInstance<AgentStreamPacket.Event>().any {
                !it.event.partial && !it.event.isUser && it.event.text == answer
            })
            assertEquals(session.sessionId, (packets.last() as AgentStreamPacket.Done).sessionId)
            return session.sessionId
        }
        try {
            runBlocking {
                withTimeout(30_000) {
                    val id = turn(null, "fixture first", "fixture original reply")
                    turn(id, "fixture changed", "fixture alternate reply", AgentChatModel("gpt-6.2", "low"))
                    val before = repo.getSession(id, target)
                    assertEquals("gpt-6.2", before.chatModel?.id)
                    assertEquals("low", before.chatModel?.thinkingLevel)
                    val users = before.events.filter { it.isUser }
                    assertEquals(listOf("fixture first", "fixture changed"), users.map { it.text })
                    val second = requireNotNull(users.last().id)
                    repo.compactSession(id, target)
                    withTimeout(10_000) {
                        while (true) {
                            val state = repo.getSession(id, target)
                            if (!state.running && state.events.flatMap { it.parts }.any {
                                    it.type == "compaction" && it.status == "completed" && it.text == checkpoint
                                }) break
                            delay(50)
                        }
                    }
                    turn(id, "fixture following", "fixture checkpoint reply")
                    val kept = repo.rollbackSession(id, second)
                    assertEquals(before.events.take(2).map { it.id }, kept.events.map { it.id })
                    assertEquals("fixture original reply", kept.events.last().text)
                    try {
                        repo.rollbackSession(id, second)
                        error("rollback accepted a removed event")
                    } catch (e: ApiException) {
                        assertEquals(400, e.statusCode)
                    }
                    turn(id, "fixture retry", "fixture rollback reply", AgentChatModel("gpt-5.4", "high"))
                    val state = repo.getSession(id, target)
                    assertEquals("gpt-5.4", state.chatModel?.id)
                    assertEquals("high", state.chatModel?.thinkingLevel)
                    assertEquals(
                        listOf("fixture first", "fixture original reply", "fixture retry", "fixture rollback reply"),
                        state.events.map { it.text },
                    )
                }
            }
        } finally {
            store.deleteTarget(target.id)
        }
    }
}
