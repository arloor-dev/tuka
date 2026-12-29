package com.arloor.tuka.feature.agent

import com.arloor.tuka.core.agent.AgentEvent
import com.arloor.tuka.core.agent.RunEventsResponse
import com.arloor.tuka.core.agent.RunSnapshot
import com.arloor.tuka.core.agent.RunStreamEvent
import com.arloor.tuka.core.agent.isConnectivityApiError
import com.arloor.tuka.core.network.ApiException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.catch
import kotlinx.coroutines.flow.produceIn
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

internal const val SESSION_SYNC_INTERVAL_MS = 1_500L
private val retryDelaysMs = longArrayOf(250, 750)
private const val POLLS_PER_PROBE = 4
private const val RETRY_HANDSHAKE_MS = 5_000L

internal data class RunSyncExit(val reset: Boolean = false, val failureCode: String = "")

// After eviction the session-only endpoint returns the retained suffix.
// Older daemons omit its identity, so keep history polling in that case.
internal fun RunEventsResponse.canResume(bound: RunSnapshot): Boolean =
    running && !resetRequired && !hasMore && nextCursor > 0 && nextCursor >= events.size &&
        runId.isNotBlank() && runId == bound.active?.runId && bootId == bound.bootId &&
        historyEpoch == bound.historyEpoch

// Neither response bodies nor exception messages are safe to include in logcat.
private fun Throwable.syncReason(): String =
    (this as? ApiException)?.statusCode?.let { "http_$it" } ?: (cause ?: this).javaClass.simpleName

/** One run, one writer. Only reconciliation may replace the displayed history and restart at zero. */
internal suspend fun followSharedRun(
    bound: RunSnapshot,
    startPolling: Boolean,
    isCurrent: () -> Boolean,
    subscribe: (Long) -> Flow<RunStreamEvent>,
    poll: suspend (Long) -> RunEventsResponse,
    onEvents: (List<AgentEvent>) -> Unit,
    onInput: (String) -> Unit,
    onPage: (RunEventsResponse) -> Unit,
    log: (String) -> Unit,
    initialCursor: Long = 0,
): RunSyncExit = coroutineScope {
    val expectedRun = requireNotNull(bound.active).runId
    var cursor = initialCursor
    var committed: String? = null
    var failures = if (startPolling) retryDelaysMs.size + 1 else 0
    val coalescer = StreamEventCoalescer(this) { if (isCurrent()) onEvents(it) }

    fun reset(reason: String): RunSyncExit {
        log("history reason=$reason cursor=$cursor")
        return RunSyncExit(reset = true)
    }

    fun RunEventsResponse.stale() = resetRequired ||
        (runId.isNotEmpty() && runId != expectedRun) ||
        (bootId.isNotEmpty() && bootId != bound.bootId) ||
        (historyEpoch != null && historyEpoch != bound.historyEpoch)

    fun confirm(eventId: String?) {
        if (!eventId.isNullOrBlank() && eventId != committed) {
            coalescer.flush()
            onInput(eventId)
            committed = eventId
        }
    }

    while (isCurrent()) {
        ensureActive()
        val probing = failures > retryDelaysMs.size
        if (probing) {
            var polls = 0
            while (polls < POLLS_PER_PROBE) {
                ensureActive()
                if (!isCurrent()) return@coroutineScope RunSyncExit()
                val page = try {
                    poll(cursor)
                } catch (e: Exception) {
                    if (e is CancellationException) throw e
                    log("poll_failed reason=${e.syncReason()} cursor=$cursor")
                    if (!isConnectivityApiError(e)) {
                        delay(SESSION_SYNC_INTERVAL_MS)
                        return@coroutineScope RunSyncExit()
                    }
                    // A transient poll failure is not evidence that the cursor expired.
                    null
                }
                ensureActive()
                if (!isCurrent()) return@coroutineScope RunSyncExit()
                if (page != null) {
                    if (page.stale()) {
                        return@coroutineScope reset("poll_reset")
                    }
                    if (page.nextCursor != cursor + page.events.size || page.hasMore && page.events.isEmpty()) {
                        return@coroutineScope reset("poll_cursor")
                    }
                    confirm(page.eventId)
                    onEvents(page.events)
                    onPage(page)
                    cursor = page.nextCursor
                    if (page.hasMore) continue
                    if (!page.running) return@coroutineScope RunSyncExit(failureCode = page.code)
                }
                polls++
                if (polls < POLLS_PER_PROBE) delay(SESSION_SYNC_INTERVAL_MS)
            }
        }

        // Use the gap before the next poll for the probe. A stalled handshake must
        // not hold up polling for the normal 55s SSE idle timeout.
        val nextPoll = if (probing) launch { delay(SESSION_SYNC_INTERVAL_MS) } else null
        var reason = "eof"
        var denied = false
        val frames = subscribe(cursor).catch { error ->
            if (error is CancellationException || error !is Exception) throw error
            reason = error.syncReason()
            denied = error is ApiException && (error.statusCode == 401 || error.statusCode == 403)
        }.produceIn(this)
        try {
            val iterator = frames.iterator()
            val first = if (failures > 0) {
                val timeoutMs = if (probing) SESSION_SYNC_INTERVAL_MS else RETRY_HANDSHAKE_MS
                withTimeoutOrNull(timeoutMs) { iterator.hasNext() }
            } else iterator.hasNext()
            if (first == null) reason = "handshake_timeout"
            var hasFrame = first == true
            var announced = false
            while (hasFrame) {
                ensureActive()
                if (!isCurrent()) return@coroutineScope RunSyncExit()
                when (val frame = iterator.next()) {
                    is RunStreamEvent.Session -> {
                        if (announced || !bound.matches(frame)) return@coroutineScope reset("session_mismatch")
                        announced = true
                        log("sse_connected cursor=$cursor probe=$probing")
                    }
                    is RunStreamEvent.InputCommitted -> {
                        if (!announced || frame.runId != expectedRun) return@coroutineScope reset("input_mismatch")
                        confirm(frame.eventId)
                    }
                    is RunStreamEvent.Event -> {
                        if (!announced) return@coroutineScope reset("missing_session")
                        coalescer.enqueue(frame.event)
                        cursor++
                        // Session + EOF alone is not a recovery: bound retries even on flapping links.
                        failures = 0
                    }
                    is RunStreamEvent.Cursor -> {
                        // The Go daemon can repeat the current cursor before session while admitting a run.
                        if (frame.nextCursor != cursor) return@coroutineScope reset("sse_cursor")
                        if (announced && frame.continuation != null) {
                            if (frame.continuation.stale()) return@coroutineScope reset("sse_continuation")
                            coalescer.flush()
                            onPage(frame.continuation)
                        }
                    }
                    is RunStreamEvent.Terminal -> {
                        val page = frame.page
                        if (page.stale()) return@coroutineScope reset("sse_terminal")
                        // A very fast run can park without any cursor frame. Apply
                        // its final state before the history fetch, which may fail.
                        if (announced && page.runId == expectedRun && page.bootId == bound.bootId) {
                            confirm(page.eventId)
                            coalescer.flush()
                            onPage(page)
                        }
                        return@coroutineScope RunSyncExit(failureCode = page.code)
                    }
                    is RunStreamEvent.Reset -> return@coroutineScope reset("sse_reset")
                }
                hasFrame = iterator.hasNext()
            }
            if (!denied && failures > retryDelaysMs.size) nextPoll?.join()
        } finally {
            nextPoll?.cancel()
            frames.cancel()
            if (isActive) coalescer.flush() else coalescer.discard()
        }
        ensureActive()
        if (denied) {
            log("sse_denied reason=$reason")
            return@coroutineScope RunSyncExit()
        }
        val backoff = retryDelaysMs.getOrNull(failures)
        failures++
        if (backoff != null) {
            log("sse_retry reason=$reason cursor=$cursor delayMs=$backoff")
            delay(backoff)
        } else {
            log("polling reason=$reason cursor=$cursor probe=$probing")
        }
    }
    RunSyncExit()
}
