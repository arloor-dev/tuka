package com.anonymous.stocknative.nativeapp.feature.agent

import com.anonymous.stocknative.nativeapp.core.agent.AgentEvent
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * Coalescing interval for high-frequency partial SSE streaming deltas (~20 fps),
 * aligned with desktop `STREAM_UI_FLUSH_INTERVAL`.
 * First token and non-partial/control events still flush immediately with 0 ms delay.
 */
internal const val STREAM_UI_FLUSH_INTERVAL_MS = 50L

internal fun isCoalesceableStreamEvent(event: AgentEvent): Boolean =
    event.partial && !event.reset && event.error == null

internal class StreamEventCoalescer(
    private val scope: CoroutineScope,
    private val intervalMs: Long = STREAM_UI_FLUSH_INTERVAL_MS,
    private val nowMs: () -> Long = { System.nanoTime() / 1_000_000L },
    private val onFlush: (List<AgentEvent>) -> Unit,
) {
    private val pending = ArrayList<AgentEvent>()
    private var lastFlushAtMs: Long? = null
    private var scheduledFlushJob: Job? = null

    fun enqueue(event: AgentEvent) {
        pending.add(event)
        if (!isCoalesceableStreamEvent(event)) {
            flush()
            return
        }
        val now = nowMs()
        val last = lastFlushAtMs
        if (last == null || (now - last) >= intervalMs) {
            flush(now)
            return
        }
        if (scheduledFlushJob?.isActive == true) return
        val remaining = (intervalMs - (now - last)).coerceAtLeast(1L)
        scheduledFlushJob = scope.launch {
            delay(remaining)
            scheduledFlushJob = null
            if (pending.isNotEmpty()) {
                flush()
            }
        }
    }

    fun flush(timestampMs: Long = nowMs()) {
        scheduledFlushJob?.cancel()
        scheduledFlushJob = null
        if (pending.isEmpty()) return
        val batch = ArrayList(pending)
        pending.clear()
        lastFlushAtMs = timestampMs
        onFlush(batch)
    }

    fun discard() {
        scheduledFlushJob?.cancel()
        scheduledFlushJob = null
        pending.clear()
    }
}
