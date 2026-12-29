package com.arloor.tuka.feature.agent

import com.arloor.tuka.core.agent.TukaTarget
import com.arloor.tuka.core.network.ApiException
import com.arloor.tuka.feature.PageRead
import com.arloor.tuka.feature.ReadIntent
import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.delay
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.withContext
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class PageReadTest {
    private val target = TukaTarget(id = "a", name = "test", baseUrl = "https://example.invalid", token = "")
    private val first = SessionPageKey(target, "query", false)

    @Test
    fun independentOwnersOverlapAndOnlyMatchingInflightRequestsJoin() = runTest {
        val drawer = PageRead<SessionPageKey>()
        val anotherWindow = PageRead<SessionPageKey>()
        val more = PageRead<SessionPageKey>()
        val release = CompletableDeferred<Unit>()
        val log = mutableListOf<String>()
        repeat(10) {
            drawer.launch(this, first) { log += "first"; release.await(); log += "done" }
            anotherWindow.launch(this, first) { log += "other"; delay(1); log += "other-done" }
            more.launch(this, first.copy(cursor = "2")) { log += "more"; delay(1); log += "more-done" }
        }
        runCurrent()
        assertEquals(listOf("first", "other", "more"), log)
        advanceTimeBy(2)
        assertEquals(listOf("other-done", "more-done"), log.takeLast(2))
        assertTrue(drawer.isActive)
        repeat(10) { n -> drawer.launch(this, first, ReadIntent.CHANGED) { log += "fresh-$n" } }
        drawer.launch(this, first) { log += "duplicate" }
        release.complete(Unit)
        runCurrent()
        assertEquals(listOf("done", "fresh-9"), log.takeLast(2))
        assertEquals(7, log.size)
        assertFalse(drawer.isActive)
        drawer.launch(this, first) { log += "again" }
        runCurrent()
        assertEquals("again", log.last())
    }

    @Test
    fun changedParametersReplaceOnlyTheOldResultAndCancelItsTail() = runTest {
        val drawer = PageRead<SessionPageKey>()
        for (key in listOf(
            first.copy(query = "other"), first.copy(starredOnly = true), first.copy(limit = 40),
            first.copy(cursor = "a"), first.copy(target = target.copy(id = "b")),
            first.copy(target = target.copy(baseUrl = "https://other.invalid")),
            first.copy(target = target.copy(token = "rotated")),
        )) {
            val log = mutableListOf<String>()
            drawer.launch(this, first) {
                try { delay(300); log += "stale" } finally { withContext(NonCancellable) { delay(10) } }
            }
            runCurrent()
            drawer.launch(this, first, ReadIntent.CHANGED) { log += "stale-tail" }
            drawer.launch(this, key) { log += "started"; delay(20); log += "latest" }
            advanceTimeBy(15)
            drawer.launch(this, key) { log += "unexpected" }
            advanceTimeBy(10)
            assertEquals(listOf("started", "latest"), log)
        }
    }

    @Test
    fun initialDetailQueuesOneReconciliationAndNavigationCancelsIt() = runTest {
        val slot = PageRead<ChatReadKey>()
        val key = ChatReadKey(target, "main", null, 1L)
        val log = mutableListOf<String>()
        slot.launch(this, key) { log += "initial"; delay(100) }
        runCurrent()
        repeat(8) {
            slot.launch(this, key, ReadIntent.CHANGED) { log += "reconcile"; delay(100); log += "stale" }
            slot.launch(this, key) { log += "duplicate" }
        }
        advanceTimeBy(101)
        assertEquals(listOf("initial", "reconcile"), log)
        slot.launch(this, key, ReadIntent.CHANGED) { log += "stale-tail" }
        slot.launch(this, key.copy(sessionId = "another", epoch = 2L)) { log += "another" }
        advanceTimeBy(200)
        assertEquals(listOf("initial", "reconcile", "another"), log)
    }

    @Test
    fun sameTargetAfterBootOrMutationCannotJoinPriorSnapshot() = runTest {
        val slot = PageRead<ChatReadKey>()
        val key = ChatReadKey(target, "main", null, 1L)
        val results = mutableListOf<String>()
        slot.launch(this, key) { delay(100); results += "old" }
        runCurrent()
        slot.launch(this, key, ReadIntent.RELOAD) { results += "after-write" }
        runCurrent()
        slot.launch(this, key) { delay(100); results += "old-boot" }
        runCurrent()
        slot.cancel()
        slot.launch(this, key) { results += "new-boot"; delay(100); results += "stale" }
        runCurrent()
        slot.launch(this, key.copy(epoch = 2L)) { results += "reopened"; delay(100); results += "late" }
        runCurrent()
        slot.launch(this, key.copy(sessionId = "side", parent = "main", epoch = 2L)) { results += "side" }
        advanceTimeBy(200)
        assertEquals(listOf("after-write", "new-boot", "reopened", "side"), results)
    }

    @Test
    fun chatRolesProvidersAndAdoptedDraftsAreDifferentReads() = runTest {
        val state = AgentUiState(activeTarget = target, activeSessionId = "s", conversationEpoch = 4L)
        val slot = PageRead<ChatReadKey>()
        val seen = mutableListOf<ChatReadKey>()
        val keys = listOf(
            state.copy(activeSessionId = null).chatReadKey(provider = "one"),
            state.chatReadKey(provider = "one"),
            state.chatReadKey(provider = "two"),
            state.copy(sideParent = "parent").chatReadKey(provider = "two"),
            state.copy(sideParent = "other").chatReadKey(provider = "two"),
        )
        for (key in keys) {
            repeat(2) { slot.launch(this, key) { seen += key; delay(1) } }
            runCurrent()
        }
        assertEquals(keys, seen)
    }

    @Test
    fun retryIsInsideThePageAndCancellationInterruptsBackoff() = runTest {
        val slot = PageRead<SessionPageKey>()
        val times = mutableListOf<Long>()
        var applied = "last good"
        slot.launch(this, first) {
            applied = readSessionPage {
                times += testScheduler.currentTime
                when (times.size) {
                    1 -> throw IOException()
                    2 -> throw ApiException("busy", statusCode = 503)
                    else -> "recovered"
                }
            }.getOrDefault("failure")
        }
        advanceTimeBy(3999)
        assertEquals("last good", applied)
        slot.launch(this, first) { applied = "duplicate" }
        advanceTimeBy(2)
        assertEquals(listOf(0L, 1200L, 4000L), times)
        assertEquals("recovered", applied)
        var tries = 0
        slot.launch(this, first) { readSessionPage<Unit> { tries++; throw IOException() } }
        runCurrent()
        slot.cancel()
        advanceTimeBy(5000)
        assertEquals(1, tries)
        assertTrue(readSessionPage<Unit> { tries++; throw ApiException("denied", statusCode = 403) }.isFailure)
        assertEquals(2, tries)
        assertTrue(readSessionPage<Unit> { tries++; throw IOException() }.isFailure)
        assertEquals(5, tries)
    }
}
