package com.arloor.tuka.feature.agent

import com.arloor.tuka.core.agent.AsyncTaskView
import com.arloor.tuka.core.agent.AsyncTaskTail
import com.arloor.tuka.core.agent.AsyncResult
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class AsyncTaskCardsTest {
    @Test fun delegationRefreshNeverSendsAnOutputCursor() {
        val task = AsyncTaskView("one", "chat", "browser_agent", "running", 2)
        val ref = "/__tuka_async__/chat/one/4b2c2d5a-64a7-449d-8948-90988d553ff1.png"
        val data = AsyncTaskTail(task, result = AsyncResult(screenshots = listOf(
            ref, ref + "/..", ref.replace("one", "two"), ref.replace("chat", "foreign"), "https://example.com/",
        )))
        assertEquals(null, data.resumeCursor)
        assertEquals(1, data.gallery().size)
        assertEquals(null, data.copy(task = task.copy(tool = "computer_agent")).resumeCursor)
        val shell = AsyncTaskTail(task.copy(tool = "shell"), next = 4, totalBytes = 8)
        assertEquals(4L, shell.resumeCursor)
        assertEquals(null, shell.copy(totalBytes = 9000).resumeCursor)
    }

    @Test fun outputIsScopedConflatedAndRepairedAfterReconnect() = runTest {
        val updates = MutableSharedFlow<AsyncTaskView?>(extraBufferCapacity = 16)
        val task = AsyncTaskView("one", "chat", "shell", "running", 1, stdoutBytes = 5)
        var reads = 0
        val job = launch {
            updates.tailSignals("chat", "one", false).collect {
                reads++
                delay(100)
            }
        }
        runCurrent()
        assertEquals(1, reads)
        updates.emit(task.copy(sessionId = "other"))
        updates.emit(task.copy(taskId = "other"))
        advanceTimeBy(1000)
        assertEquals(1, reads)
        updates.emit(task)
        runCurrent()
        repeat(8) { updates.emit(task.copy(stdoutBytes = 6L + it)) }
        advanceTimeBy(500)
        assertEquals(3, reads)
        updates.emit(task.copy(stderrBytes = 100))
        advanceTimeBy(500)
        assertEquals(3, reads)
        updates.emit(null)
        advanceTimeBy(500)
        assertEquals(4, reads)
        updates.emit(task.copy(revision = 2, status = "cancelled", finishedAt = 1))
        advanceTimeBy(15_000)
        assertEquals(6, reads)
        job.cancel()
        runCurrent()
        assertEquals(0, updates.subscriptionCount.value)
    }
}
