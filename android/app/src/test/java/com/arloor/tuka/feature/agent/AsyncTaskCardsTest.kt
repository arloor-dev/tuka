package com.arloor.tuka.feature.agent

import com.arloor.tuka.core.agent.AgentEvent
import com.arloor.tuka.core.agent.AgentPart
import com.arloor.tuka.core.agent.AsyncTaskView
import com.arloor.tuka.core.agent.AsyncTaskTail
import com.arloor.tuka.core.agent.AsyncResult
import com.arloor.tuka.core.network.ApiException
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.Json
import org.junit.Assert.assertEquals
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class AsyncTaskCardsTest {
    @Test fun missingForegroundBufferIsNotProofOfExecutionOrNetworkFailure() {
        assertEquals(ShellStreamState.Waiting, shellStreamState(ApiException("missing", statusCode = 404)))
        assertEquals(ShellStreamState.Retry, shellStreamState(ApiException("offline")))
        assertEquals(ShellStreamState.Retry, shellStreamState(ApiException("server", statusCode = 500)))
        assertEquals(ShellStreamState.Live, shellStreamState(null))
    }

    @Test fun fastForegroundCommandFinishesFromTranscriptWithoutLiveBytes() {
        val req = ForegroundShellRequest("run", "call", "uname", "", false, true, null, false, "", "")
        val part = AgentPart(type = "tool_result", name = "shell", callId = "call",
            result = Json.parseToJsonElement("""{"exit_code":0,"stdout":"Darwin\n","stderr":""}"""))
        val event = AgentEvent(invocationId = "run", parts = listOf(part))
        assertEquals(null, req.completedFrom(listOf(event.copy(invocationId = "another"))))
        assertEquals(null, req.completedFrom(listOf(event.copy(parts = listOf(part.copy(callId = "other"))))))
        val receipt = Json.parseToJsonElement("""{"background":true,"completed":false,"task_id":"bg"}""")
        assertEquals(null, req.completedFrom(listOf(event.copy(parts = listOf(part.copy(result = receipt))))))
        assertEquals(req.copy(completed = true, running = false, stdout = "Darwin\n", exitCode = 0),
            req.completedFrom(listOf(event)))
        val timeout = Json.parseToJsonElement("""{"exit_code":-1,"timed_out":true,"stderr":"timeout"}""")
        assertEquals(req.copy(completed = true, running = false, timedOut = true, stderr = "timeout", exitCode = -1),
            req.completedFrom(listOf(event.copy(parts = listOf(part.copy(result = timeout))))))
    }

    @Test fun silentCommandRegistrationRefreshesWaitingSheetImmediately() = runTest {
        val updates = MutableSharedFlow<AgentViewModel.InlineShellSignal?>(extraBufferCapacity = 8)
        val signal = AgentViewModel.InlineShellSignal("sid", "run", "call", "running", 0, 0)
        var reads = 0
        val job = launch { updates.inlineShellSignals("sid", "run", "call", false).collect { reads++ } }
        runCurrent()
        updates.emit(signal.copy(sessionId = "other"))
        runCurrent()
        assertEquals(1, reads)
        updates.emit(signal)
        runCurrent()
        assertEquals(2, reads)
        updates.emit(signal)
        runCurrent()
        assertEquals(2, reads)
        job.cancel()
    }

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

    @Test fun historicalLinkNeverSubstitutesAnotherTasksOutput() {
        val page = List(64) { AsyncTaskView("new-$it", "chat", "shell", "running", 1) }
        val target = AsyncTaskView("old", "chat", "shell", "succeeded", 5, finishedAt = 100)
        assertEquals(null, resolveShellTask(page, "chat", "old", null))
        assertEquals(null, resolveShellTask(page, "chat", "old", page.first()))
        assertEquals(null, resolveShellTask(page, "chat", "old", target.copy(sessionId = "other")))
        assertEquals(null, resolveShellTask(page, "chat", "old", target.copy(tool = "browser_agent")))
        assertEquals(target, resolveShellTask(page, "chat", "old", target))
        assertEquals(page[1], resolveShellTask(page, "chat", "new-1", target))
        val stale = target.copy(status = "running", finishedAt = null, revision = 3)
        assertEquals(target, resolveShellTask(listOf(stale), "chat", "old", target))
        assertEquals(target, resolveShellTask(listOf(target), "chat", "old", stale))
    }

    @Test fun helpersFormatPreviewBytesAndSortActiveFirst() {
        val finished = AsyncTaskView(
            taskId = "done-1",
            sessionId = "chat",
            tool = "shell",
            status = "succeeded",
            revision = 3,
            startedAt = 200L,
            finishedAt = 250L,
            command = "echo   hello\nworld",
            workingDirectory = "/tmp",
            exitCode = 0,
        )
        val running = AsyncTaskView(
            taskId = "run-1",
            sessionId = "chat",
            tool = "shell",
            status = "running",
            revision = 2,
            startedAt = 100L,
            command = "for i in 1 2 3; do echo tick; sleep 2; done",
        )
        val sorted = sortBackgroundTasks(listOf(finished, running))
        assertEquals(listOf("run-1", "done-1"), sorted.map { it.taskId })
        assertEquals("echo hello world", compactTaskCommandPreview(finished, maxChars = 40))
        assertEquals("for i in 1…", compactTaskCommandPreview(running, maxChars = 11))
        assertEquals("", formatTaskByteCount(0L))
        assertEquals("512B", formatTaskByteCount(512L))
        assertEquals("1.5K", formatTaskByteCount(1536L))
    }
}
