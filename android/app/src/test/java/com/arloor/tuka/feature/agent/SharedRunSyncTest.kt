package com.arloor.tuka.feature.agent

import com.arloor.tuka.core.agent.AgentEvent
import com.arloor.tuka.core.agent.AgentPart
import com.arloor.tuka.core.agent.AgentPendingQuestion
import com.arloor.tuka.core.agent.RunEventsResponse
import com.arloor.tuka.core.agent.RunSnapshot
import com.arloor.tuka.core.agent.RunStreamEvent
import com.arloor.tuka.core.agent.SessionAttempt
import com.arloor.tuka.core.agent.contractJson
import com.arloor.tuka.core.agent.readRunStream
import com.arloor.tuka.core.network.ApiException
import java.io.IOException
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.flowOf
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import okio.Buffer
import org.junit.Assert.*
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class SharedRunSyncTest {
    private val bound = RunSnapshot("s", bootId = "b", revision = 8, historyEpoch = 2, gate = "ready",
        active = SessionAttempt("r", "message", "running"))
    private val session = RunStreamEvent.Session("s", "b", "r", 2)
    private val input = RunStreamEvent.InputCommitted("r", "user1", 9)
    private val done = RunStreamEvent.Done(RunEventsResponse())
    private val logs = mutableListOf<String>()
    private val inputs = mutableListOf<String>()
    private val subscriptions = mutableListOf<Long>()
    private val polls = mutableListOf<Long>()
    private val pages = mutableListOf<RunEventsResponse>()
    private var events = emptyList<AgentEvent>()
    private var current = true

    private fun delta(text: String) = RunStreamEvent.Event(AgentEvent(
        id = text, responseId = "response", invocationId = "r", partial = true,
        parts = listOf(AgentPart("text", text = text)),
    ))

    private suspend fun follow(
        startPolling: Boolean = false,
        poll: suspend (Long) -> RunEventsResponse = { throw AssertionError("unexpected poll") },
        initialCursor: Long = 0,
        stream: (Long) -> Flow<RunStreamEvent>,
    ) = followSharedRun(
        bound, startPolling, initialCursor = initialCursor, isCurrent = { current },
        subscribe = { subscriptions += it; stream(it) },
        poll = { polls += it; poll(it) },
        onEvents = { events = it.fold(events, ::mergeIncomingEvent) },
        onInput = { inputs += it }, onPage = { pages += it }, log = { logs += it },
    )

    @Test fun sameCursorCanRestoreAndClearQuestionAndEarlyToolsAfterReconnect() = runTest {
        val frames = mutableListOf<RunStreamEvent>()
        readRunStream(Buffer().writeUtf8(
            """
            event: cursor
            data: {"nextCursor":1,"revision":9,"pendingQuestion":{"sessionId":"s","requestId":"q"},"earlyToolResults":[{"callId":"a","name":"shell"}]}

            event: cursor
            data: {"nextCursor":1,"revision":9}

            event: cursor
            data: {"nextCursor":1,"revision":10,"pendingQuestion":null,"earlyToolResults":[]}

            """.trimIndent(),
        ), contractJson, frames::add)
        val exit = follow { cursor ->
            if (cursor == 0L) flowOf(session, delta("甲"))
            else flowOf(frames.first(), session, *frames.toTypedArray(), done)
        }
        assertEquals(RunSyncExit(), exit)
        assertEquals(listOf(0L, 1L), subscriptions)
        assertEquals(2, pages.size)
        assertEquals("q", pages.first().pendingQuestion?.requestId)
        assertEquals("a", pages.first().earlyToolResults.single().callId)
        assertNull(pages.last().pendingQuestion)
        assertTrue(pages.last().earlyToolResults.isEmpty())
    }

    @Test fun pollConfirmsInputOnceAndTerminalDeliversQuestionEvenWithoutACursor() = runTest {
        val page = RunEventsResponse(bootId = "b", runId = "r", historyEpoch = 2, eventId = "user1")
        val question = AgentPendingQuestion(sessionId = "s", requestId = "q")
        val parked = RunStreamEvent.Done(page.copy(status = "waiting_for_user", pendingQuestion = question))
        assertEquals(RunSyncExit(), follow(true, { page.copy(running = true) }) { flowOf(session, input, parked) })
        assertEquals(listOf("user1"), inputs)
        assertEquals(question, pages.last().pendingQuestion)
        pages.clear()
        assertTrue(follow { flowOf(session, parked.copy(page = parked.page.copy(runId = "other"))) }.reset)
        assertTrue(follow { flowOf(session, parked.copy(page = parked.page.copy(bootId = "old"))) }.reset)
        assertTrue(pages.isEmpty())
    }

    @Test fun evictionResumesOnlyAtTheTailOfTheSameLiveRun() = runTest {
        val tail = RunEventsResponse(
            running = true, runId = "r", bootId = "b", historyEpoch = 2,
            nextCursor = 4102, events = listOf(delta("甲").event),
        )
        assertTrue(tail.canResume(bound))
        for (stale in listOf(
            tail.copy(bootId = "old"), tail.copy(runId = "next"), tail.copy(historyEpoch = 3),
            tail.copy(runId = "", bootId = "", historyEpoch = null), tail.copy(resetRequired = true),
            tail.copy(hasMore = true), tail.copy(running = false), tail.copy(nextCursor = 0),
        )) assertFalse(stale.canResume(bound))
        events = tail.events
        val exit = follow(initialCursor = tail.nextCursor) {
            flowOf(session, delta("乙"), RunStreamEvent.Cursor(4103, 8), done)
        }
        assertEquals(RunSyncExit(), exit)
        assertEquals(listOf(4102L), subscriptions)
        assertEquals("甲乙", events.single().text)
    }

    @Test fun admittingCursorDoesNotResetTheStreamOrAuthorizeEvents() = runTest {
        val heartbeat = RunStreamEvent.Cursor(0, 8)
        val exit = follow { flowOf(heartbeat, heartbeat, session, delta("甲"), done) }
        assertEquals(RunSyncExit(), exit)
        assertEquals("甲", events.single().text)
        assertTrue(follow { flowOf(heartbeat, delta("stale")) }.reset)
        assertTrue(follow { flowOf(RunStreamEvent.Cursor(1, 8), session) }.reset)
        assertEquals("甲", events.single().text)
    }

    @Test fun disconnectBeforeCursorFlushesPendingTextAndResumesWithoutReplayingInput() = runTest {
        val exit = follow { cursor ->
            if (cursor == 0L) flow {
                emit(session)
                emit(input)
                emit(delta("甲"))
                emit(delta("乙"))
                throw IOException("sensitive transport detail")
            } else {
                assertEquals("甲乙", events.single().text)
                flowOf(session, input, delta("丙"), RunStreamEvent.Cursor(3, 10), done)
            }
        }
        assertEquals(RunSyncExit(), exit)
        assertEquals(listOf(0L, 2L), subscriptions)
        assertEquals(250L, testScheduler.currentTime)
        assertEquals(listOf("user1"), inputs)
        assertEquals("甲乙丙", events.single().text)
        assertTrue(logs.any { "IOException" in it })
        assertFalse(logs.any { "sensitive" in it || "甲" in it })
    }

    @Test fun repeatedEofFallsBackThenProbeResumesAfterLastPollAndDrainsPages() = runTest {
        val times = mutableListOf<Long>()
        follow(poll = { cursor ->
            times += testScheduler.currentTime
            RunEventsResponse(events = listOf(delta("$cursor").event), nextCursor = cursor + 1,
                running = true, hasMore = cursor == 1L)
        }) {
            when (subscriptions.size) {
                1 -> flowOf(session, delta("0"))
                2, 3 -> flowOf(session)
                else -> flowOf(session, delta("6"), RunStreamEvent.Cursor(7, 10), done)
            }
        }
        assertEquals(listOf(0L, 1L, 1L, 6L), subscriptions)
        assertEquals(listOf(1L, 2L, 3L, 4L, 5L), polls)
        assertEquals(listOf(1000L, 1000L, 2500L, 4000L, 5500L), times)
        assertEquals(5500L, testScheduler.currentTime)
        assertEquals("0123456", events.single().text)
        assertTrue(logs.any { "polling reason=eof" in it })
        assertTrue(logs.any { "sse_connected cursor=6 probe=true" in it })
    }

    @Test fun stalledProbeIsCancelledWithinPollIntervalAndLaterProbeCanRecover() = runTest {
        var closed = false
        val times = mutableListOf<Long>()
        follow(startPolling = true, poll = {
            times += testScheduler.currentTime
            RunEventsResponse(running = true)
        }) {
            if (subscriptions.size == 1) flow {
                try { awaitCancellation() } finally { closed = true }
            } else flowOf(session, done)
        }
        assertTrue(closed)
        assertTrue(logs.any { "handshake_timeout" in it })
        assertEquals(List(8) { it * 1500L }, times)
        assertEquals(listOf(0L, 0L), subscriptions)
    }

    @Test fun repeatedProbeEofDoesNotSpinAndPollTerminalStopsRecovery() = runTest {
        val exit = follow(startPolling = true, poll = {
            RunEventsResponse(running = polls.size < 5, code = "interrupted")
        }) { flowOf(session) }
        assertEquals(6000L, testScheduler.currentTime)
        assertEquals(1, subscriptions.size)
        assertEquals("interrupted", exit.failureCode)
    }

    @Test fun transientPollFailurePreservesCursorAndRecoveredStreamGetsFreshRetryBudget() = runTest {
        follow(startPolling = true, poll = { cursor ->
            if (polls.size == 2) throw ApiException("unavailable", statusCode = 503)
            RunEventsResponse(events = listOf(delta("$cursor").event), nextCursor = cursor + 1, running = true)
        }) {
            if (subscriptions.size == 1) flowOf(session, delta("3")) else flowOf(session, delta("4"), done)
        }
        assertEquals(listOf(0L, 1L, 1L, 2L), polls)
        assertEquals(listOf(3L, 4L), subscriptions)
        assertEquals("01234", events.single().text)
        assertEquals(4750L, testScheduler.currentTime)
    }

    @Test fun resetWrongRunAndBadCursorReconcileWithoutTransportRetries() = runTest {
        assertTrue(follow { flowOf(RunStreamEvent.Reset(RunEventsResponse())) }.reset)
        assertTrue(follow { flowOf(session.copy(runId = "other"), delta("stale")) }.reset)
        assertTrue(follow { flowOf(session, RunStreamEvent.Cursor(1, 9)) }.reset)
        assertTrue(follow(true, { RunEventsResponse(historyEpoch = 3) }) { error("unexpected SSE") }.reset)
        assertEquals(listOf(0L, 0L, 0L), subscriptions)
        assertTrue(events.isEmpty())
        assertEquals(0L, testScheduler.currentTime)
    }

    @Test fun businessErrorAndPermissionFailureAreNotRetried() = runTest {
        val failure = RunStreamEvent.Error(RunEventsResponse(code = "media_missing"))
        assertEquals("media_missing", follow { flowOf(session, failure) }.failureCode)
        follow { flow { throw ApiException("sensitive response", statusCode = 403) } }
        assertTrue(logs.any { "http_403" in it })
        assertFalse(logs.any { "sensitive" in it })
        assertEquals(2, subscriptions.size)
        assertEquals(0L, testScheduler.currentTime)
    }

    @Test fun runChangeDuringBackoffDoesNotSubscribeWithOldCursor() = runTest {
        val job = launch { follow { flowOf(session, delta("A")) } }
        runCurrent()
        current = false
        job.join()
        assertEquals(listOf(0L), subscriptions)
        assertTrue(logs.any { "sse_retry" in it })
    }

    @Test fun cancellationStopsReaderAndDiscardsPendingBatch() = runTest {
        var closed = false
        val job = launch {
            follow {
                flow {
                    try {
                        emit(session)
                        emit(delta("A"))
                        emit(delta("B"))
                        awaitCancellation()
                    } finally { closed = true }
                }
            }
        }
        runCurrent()
        job.cancelAndJoin()
        assertTrue(closed)
        assertEquals("A", events.single().text)
        assertFalse(logs.any { "sse_retry" in it })
    }
}
