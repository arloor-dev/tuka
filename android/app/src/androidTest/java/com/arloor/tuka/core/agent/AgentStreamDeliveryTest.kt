package com.arloor.tuka.core.agent

import android.content.Context
import android.content.ContextWrapper
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.buffer
import kotlinx.coroutines.flow.onEach
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.Json
import okhttp3.OkHttpClient
import okhttp3.Protocol
import okhttp3.Response
import okhttp3.ResponseBody.Companion.toResponseBody
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Test

class AgentStreamDeliveryTest {
    private val context = object : ContextWrapper(InstrumentationRegistry.getInstrumentation().targetContext) {
        override fun getApplicationContext(): Context = this
        override fun getSharedPreferences(name: String, mode: Int) =
            baseContext.getSharedPreferences("stream_delivery_$name", mode)
    }
    private val json = Json { ignoreUnknownKeys = true }
    private val store = TukaTargetStore(context, json)
    private val target = store.upsertTarget("fixture", "http://127.0.0.1:1", "x".repeat(32))
    private val ids = (1..128).map { it.toString() }

    @After fun clearTarget() = store.deleteTarget(target.id)

    // Deliver a whole replay in one read while the collector can only accept
    // one frame at a time. The reader thread must wait for available space.
    private fun repository(frames: String): AgentRepository {
        val client = OkHttpClient.Builder().addInterceptor { chain ->
            Response.Builder().request(chain.request()).code(200).message("OK")
                .protocol(Protocol.HTTP_1_1).body(frames.toResponseBody()).build()
        }.build()
        return AgentRepository(client, json, store)
    }

    @Test fun slowCollectorKeepsEveryLegacyDeltaAndTerminalFrame() = runBlocking {
        val repo = repository(buildString {
            for (id in ids) append("event: event\ndata: {\"id\":\"$id\"}\n\n")
            append("event: done\ndata: {\"sessionId\":\"chat\"}\n\n")
        })
        val packets = withTimeout(10_000) {
            repo.streamMessage(null, "test").buffer(1).onEach { delay(3) }.toList()
        }
        assertEquals(ids, packets.filterIsInstance<AgentStreamPacket.Event>().map { it.event.id })
        assertEquals(AgentStreamPacket.Done("chat"), packets.last())
    }

    @Test fun slowCollectorKeepsGlobalQuestionResolutionAfterBurst() = runBlocking {
        val repo = repository(buildString {
            for (id in ids) append("data: {\"type\":\"session_run_changed\",\"payload\":\"$id\"}\n\n")
            append("data: {\"type\":\"user_question_resolved\"}\n\n")
        })
        val events = withTimeout(10_000) {
            repo.subscribeGlobalEvents(target).buffer(1).onEach { delay(3) }.toList()
        }
        assertEquals("stream_connected", events.first().type)
        assertEquals(ids.size + 2, events.size)
        assertEquals("user_question_resolved", events.last().type)
    }
}
