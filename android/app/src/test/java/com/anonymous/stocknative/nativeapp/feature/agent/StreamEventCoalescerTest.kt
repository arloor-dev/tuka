package com.anonymous.stocknative.nativeapp.feature.agent

import com.anonymous.stocknative.nativeapp.core.agent.AgentEvent
import com.anonymous.stocknative.nativeapp.core.agent.AgentPart
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class StreamEventCoalescerTest {

    private fun partialText(id: String, text: String) = AgentEvent(
        id = id,
        responseId = "resp-1",
        invocationId = "inv-1",
        author = "assistant",
        partial = true,
        parts = listOf(AgentPart(type = "text", text = text)),
    )

    private fun finalText(id: String, text: String) = AgentEvent(
        id = id,
        responseId = "resp-1",
        invocationId = "inv-1",
        author = "assistant",
        partial = false,
        parts = listOf(AgentPart(type = "text", text = text)),
    )

    @Test
    fun `first partial flushes immediately and rapid subsequent partials coalesce within 50ms`() = runTest {
        val batches = mutableListOf<List<String>>()
        val coalescer = StreamEventCoalescer(
            scope = this,
            intervalMs = STREAM_UI_FLUSH_INTERVAL_MS,
            nowMs = { testScheduler.currentTime },
            onFlush = { events -> batches += events.map { it.id.orEmpty() } },
        )

        // First token flushes at 0 ms.
        coalescer.enqueue(partialText("p1", "A"))
        assertEquals(listOf(listOf("p1")), batches)

        // Rapid deltas within the 50 ms window are coalesced into one flush.
        advanceTimeBy(10)
        coalescer.enqueue(partialText("p2", "B"))
        advanceTimeBy(10)
        coalescer.enqueue(partialText("p3", "C"))
        advanceTimeBy(10)
        coalescer.enqueue(partialText("p4", "D"))
        assertEquals(1, batches.size)

        // Reaching t = 50 ms flushes p2, p3, p4 together.
        advanceTimeBy(20)
        runCurrent()
        assertEquals(listOf(listOf("p1"), listOf("p2", "p3", "p4")), batches)
    }

    @Test
    fun `non-partial and reset events flush buffered partials immediately with zero delay`() = runTest {
        val batches = mutableListOf<List<String>>()
        val coalescer = StreamEventCoalescer(
            scope = this,
            intervalMs = STREAM_UI_FLUSH_INTERVAL_MS,
            nowMs = { testScheduler.currentTime },
            onFlush = { events -> batches += events.map { it.id.orEmpty() } },
        )

        coalescer.enqueue(partialText("p1", "A"))
        advanceTimeBy(5)
        coalescer.enqueue(partialText("p2", "B"))
        assertEquals(1, batches.size)

        // Final non-partial arrives at t = 10 ms -> flushes [p2, final] immediately.
        advanceTimeBy(5)
        coalescer.enqueue(finalText("final", "AB"))
        assertEquals(listOf(listOf("p1"), listOf("p2", "final")), batches)

        // Advancing past the old window must not emit any duplicate flush.
        advanceTimeBy(100)
        runCurrent()
        assertEquals(2, batches.size)
    }

    @Test
    fun `discard cancels pending scheduled flush and drops buffered partials`() = runTest {
        val batches = mutableListOf<List<String>>()
        val coalescer = StreamEventCoalescer(
            scope = this,
            intervalMs = STREAM_UI_FLUSH_INTERVAL_MS,
            nowMs = { testScheduler.currentTime },
            onFlush = { events -> batches += events.map { it.id.orEmpty() } },
        )

        coalescer.enqueue(partialText("p1", "A"))
        advanceTimeBy(10)
        coalescer.enqueue(partialText("p2", "B"))
        coalescer.discard()

        advanceTimeBy(100)
        runCurrent()
        assertEquals(listOf(listOf("p1")), batches)
    }
}
