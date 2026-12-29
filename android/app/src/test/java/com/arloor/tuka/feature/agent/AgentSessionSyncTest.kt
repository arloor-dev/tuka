package com.arloor.tuka.feature.agent

import com.arloor.tuka.core.agent.AgentEvent
import com.arloor.tuka.core.agent.AgentPart
import com.arloor.tuka.core.agent.ChatSession
import com.arloor.tuka.core.agent.RunEventsResponse
import com.arloor.tuka.core.agent.SessionDetailResponse
import com.arloor.tuka.core.agent.SessionListResponse
import com.arloor.tuka.core.agent.SideChatListItem
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class AgentSessionSyncTest {
    @Test
    fun openingTitleFoldsWhitespaceAndDoesNotSplitSupplementaryCharacters() {
        fun preview(text: String) = AgentEvent(parts = listOf(AgentPart("text", text))).openingTitle()
        assertEquals("首条 消息", preview(" 首条\n\t消息  "))
        val prefix = "文".repeat(26) + "🚀"
        assertEquals(prefix + "字", preview(prefix + "字"))
        assertEquals(prefix + "…", preview(prefix + "继续"))
        assertEquals("图片分析", AgentEvent(parts = listOf(AgentPart("image"))).openingTitle())
        assertEquals("文件分析", AgentEvent(parts = listOf(AgentPart("file"))).openingTitle())
    }

    @Test
    fun headerSurvivesFilteringButDoesNotLeakIntoAnotherConversation() {
        val selected = AgentUiState(sessions = listOf(ChatSession("main", "首条消息")))
            .selectRunSession("main", null, null)
        val hidden = selected.withSessionPage(SessionListResponse())
            .withSessionTitle("main", "生成标题")
        assertTrue(hidden.sessions.isEmpty())
        assertEquals("生成标题", hidden.activeSession?.title)
        val side = hidden.selectRunSession("side", null, "main")
            .withSessionTitle("side", "侧聊标题")
            .withSessionTitle("main", "已重命名")
        assertEquals("已重命名", side.activeSideParentTitle)
        assertEquals("侧聊标题", side.sideChatTitle)
        assertEquals("已重命名", side.selectRunSession("main", null, null).activeSession?.title)
        val other = hidden.selectRunSession("other", null, null).withSessionTitle("main", "迟到的标题")
        assertEquals(null, other.activeSession)
        assertEquals(null, hidden.selectRunSession(null, null, null).activeSession)
    }

    @Test
    fun lateReadsKeepOnlyOverlappingTitleUpdatesAndRespectSessionIds() = runTest {
        val reads = SessionTitleReads()
        val old = ChatSession("a", "旧标题")
        val other = ChatSession("b", "不变")
        val gate = CompletableDeferred<Unit>()
        var started = 0
        val list = async {
            reads.read {
                started++
                gate.await()
                page(SessionListResponse(listOf(old, other)))
            }
        }
        val history = async {
            reads.read {
                started++
                gate.await()
                detail(SessionDetailResponse(session = old))
            }
        }
        val cancelled = launch { reads.read { started++; gate.await() } }
        runCurrent()
        assertEquals(3, started)
        reads.updated("a", "生成标题")
        cancelled.cancelAndJoin()
        reads.updated("a", "手动改名")
        gate.complete(Unit)
        assertEquals(listOf(old.copy(title = "手动改名"), other), list.await().sessions)
        assertEquals("手动改名", history.await().session?.title)
        val fresh = ChatSession("a", "断线期间改名")
        assertEquals(fresh, reads.read { detail(SessionDetailResponse(session = fresh)) }.session)
        val sides = reads.read {
            reads.updated("side", "侧聊新标题")
            sides(listOf(SideChatListItem("side", "侧聊", "a")))
        }
        assertEquals("侧聊新标题", sides.single().title)
    }

    @Test
    fun listSnapshotsReconcileEachPageWithoutOverwritingLocalStreams() {
        val first = AgentUiState(runningSessionIds = setOf("local")).withSessionPage(
            SessionListResponse(
                sessions = listOf(ChatSession("remote", running = true), ChatSession("local", running = false)),
                hasMore = true,
            ),
        )
        assertTrue(first.isSessionRunning("remote"))
        assertTrue(first.isSessionRunning("local"))
        assertFalse(first.running)
        val more = first.withSessionPage(
            SessionListResponse(sessions = listOf(ChatSession("page2", running = true))),
            append = true,
        )
        assertEquals(listOf("remote", "local", "page2"), more.sessions.map { it.id })
        assertTrue(more.isSessionRunning("remote"))
        assertTrue(more.isSessionRunning("page2"))
        val refreshed = more.withSessionPage(
            SessionListResponse(sessions = listOf(ChatSession("remote", running = false))),
        )
        assertFalse(refreshed.isSessionRunning("remote"))
        assertTrue(refreshed.isSessionRunning("local"))
    }

    @Test
    fun legacyListRefreshDoesNotEraseRunEvents() {
        val started = AgentUiState().withRemoteRun("unopened", true)
        val legacy = started.withSessionPage(SessionListResponse(sessions = listOf(ChatSession("unopened"))))
        assertTrue(legacy.isSessionRunning("unopened"))
        assertFalse(legacy.withRemoteRun("unopened", false).isSessionRunning("unopened"))
    }

    @Test
    fun immediateFailureKeepsRetryingUntilSessionSettles() = runTest {
        var fetchCount = 0
        val failures = mutableListOf<Throwable>()
        val runningStates = mutableListOf<Boolean>()

        val job = backgroundScope.launch {
            runEventSyncLoop(
                pollImmediately = true,
                intervalMs = 1_500,
                shouldContinue = { true },
                fetch = {
                    fetchCount++
                    when (fetchCount) {
                        1 -> error("temporary outage")
                        2 -> RunEventsResponse(running = true)
                        else -> RunEventsResponse(running = false)
                    }
                },
                onFailure = { failures += it },
                onBatch = { runningStates += it.running },
            )
        }

        runCurrent()
        assertEquals(1, fetchCount)
        assertEquals(1, failures.size)

        advanceTimeBy(1_500)
        runCurrent()
        assertEquals(2, fetchCount)
        assertEquals(listOf(true), runningStates)

        advanceTimeBy(1_500)
        runCurrent()
        assertEquals(3, fetchCount)
        assertEquals(listOf(true, false), runningStates)
        assertEquals(true, job.isCompleted)
    }

    @Test
    fun normalPollingWaitsBeforeFirstAttempt() = runTest {
        var fetchCount = 0

        val job = backgroundScope.launch {
            runEventSyncLoop(
                pollImmediately = false,
                intervalMs = 1_500,
                shouldContinue = { true },
                fetch = {
                    fetchCount++
                    RunEventsResponse(running = false)
                },
                onFailure = {},
                onBatch = {},
            )
        }

        runCurrent()
        assertEquals(0, fetchCount)
        advanceTimeBy(1_500)
        runCurrent()
        assertEquals(1, fetchCount)
        assertEquals(true, job.isCompleted)
    }

    @Test
    fun sessionReconciliationDetectsNewRunAndResetsCursor() = runTest {
        val requestedCursors = mutableListOf<Long>()
        val batchRunningStates = mutableListOf<Boolean>()
        val replayStarts = mutableListOf<Boolean>()
        val reconciledRunningStates = mutableListOf<Boolean>()
        var eventFetchCount = 0
        var sessionFetchCount = 0

        runSessionRecoveryLoop(
            pollImmediately = true,
            intervalMs = 1,
            shouldContinue = { true },
            fetchEvents = { cursor ->
                requestedCursors += cursor
                eventFetchCount++
                when (eventFetchCount) {
                    1 -> RunEventsResponse(nextCursor = 7, running = true)
                    2 -> RunEventsResponse(nextCursor = 8, running = false)
                    else -> RunEventsResponse(nextCursor = 1, running = false)
                }
            },
            fetchSession = {
                sessionFetchCount++
                SessionDetailResponse(running = sessionFetchCount == 1)
            },
            onFailure = { throw AssertionError("unexpected failure", it) },
            onBatch = { batch, replayFromStart ->
                batchRunningStates += batch.running
                replayStarts += replayFromStart
            },
            onSessionDetail = { reconciledRunningStates += it.running },
        )

        assertEquals(listOf(0L, 7L, 0L), requestedCursors)
        assertEquals(listOf(true, false, true), replayStarts)
        assertEquals(listOf(true, false, false), batchRunningStates)
        assertEquals(listOf(true, false), reconciledRunningStates)
        assertEquals(2, sessionFetchCount)
    }

    @Test
    fun externalRunFollowGuardsLocalStreamLoadingAndRollback() {
        assertEquals(
            ExternalRunFollowAction.START_SYNC,
            decideExternalRunFollow(
                sessionId = "feishu-1",
                activeSessionId = "feishu-1",
                conversationLoading = false,
                rollbackSessionId = null,
                hasLocalStream = false,
                hasActiveSync = false,
            ),
        )
        assertEquals(
            ExternalRunFollowAction.IGNORE,
            decideExternalRunFollow(
                sessionId = "feishu-1",
                activeSessionId = "feishu-1",
                conversationLoading = false,
                rollbackSessionId = null,
                hasLocalStream = true,
                hasActiveSync = false,
            ),
        )
        assertEquals(
            ExternalRunFollowAction.IGNORE,
            decideExternalRunFollow(
                sessionId = "feishu-1",
                activeSessionId = "feishu-1",
                conversationLoading = false,
                rollbackSessionId = "feishu-1",
                hasLocalStream = false,
                hasActiveSync = false,
            ),
        )
        assertEquals(
            ExternalRunFollowAction.DEFER_UNTIL_LOADED,
            decideExternalRunFollow(
                sessionId = "feishu-1",
                activeSessionId = "feishu-1",
                conversationLoading = true,
                rollbackSessionId = null,
                hasLocalStream = false,
                hasActiveSync = false,
            ),
        )
        assertEquals(
            ExternalRunFollowAction.IGNORE,
            decideExternalRunFollow(
                sessionId = "feishu-2",
                activeSessionId = "feishu-1",
                conversationLoading = false,
                rollbackSessionId = null,
                hasLocalStream = false,
                hasActiveSync = false,
            ),
        )
    }

    @Test fun hasMoreDrainsWithoutDelayAndResetReconcilesBeforeNextFetch() = runTest {
        val calls = mutableListOf<String>()
        var details = 0
        runSessionRecoveryLoop(
            pollImmediately = true,
            intervalMs = 1500,
            shouldContinue = { true },
            fetchEvents = { cursor ->
                calls += "events:$cursor"
                when (calls.size) {
                    1 -> RunEventsResponse(running = true, nextCursor = 128, hasMore = true)
                    2 -> RunEventsResponse(running = true, resetRequired = true)
                    else -> RunEventsResponse(running = false)
                }
            },
            fetchSession = {
                calls += "history"
                if (details == 0) assertEquals(0L, testScheduler.currentTime)
                SessionDetailResponse(running = ++details == 1)
            },
            onBatch = { page, _ -> assertFalse(page.resetRequired) },
            onSessionDetail = {},
            onFailure = { throw it },
        )
        assertEquals(listOf("events:0", "events:128", "history", "events:0", "history"), calls)
        assertEquals(1500L, testScheduler.currentTime)
    }
}
