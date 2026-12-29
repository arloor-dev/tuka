package com.arloor.tuka.feature.agent

import com.arloor.tuka.core.agent.*
import org.junit.Assert.*
import org.junit.Test

class SessionRunStateTest {
    @Test fun legacyImportIsExplicitStableAndNeverDuplicatesRemoteRows() {
        val row = QueuedAgentMessage("local", "text", "plan", emptyList(), emptyList(), "original")
        val once = listOf(row, row.copy(localId = "remote", sharedItem = true)).parkLegacy()
        assertEquals("local", once.single().localId)
        assertEquals("plan", once.single().mode)
        assertFalse(once.single().importOperation.isNullOrEmpty())
        assertTrue(once.single().importIssued > 0)
        assertEquals(once, once.parkLegacy())
    }
    @Test fun staleSnapshotsCannotReplaceCurrent() {
        val state = SessionRunState()
        fixture<List<RunSnapshot>>("cases/snapshots").forEachIndexed { index, snapshot ->
            assertEquals(index < 2, state.apply(snapshot, "fixture", "boot"))
        }
        val expected = fixture<RunSnapshot>("expected/snapshot")
        assertEquals(expected, state["side"])
        assertEquals(RunError("run", "interrupted"), state["side"]?.lastRunError)
        val recovered = expected.copy(revision = expected.revision + 1, lastRunError = null)
        assertTrue(state.apply(recovered, "fixture", "boot"))
        assertFalse(state.apply(expected, "fixture", "boot"))
        assertEquals(recovered, state["side"])
        state.clear()
        assertNull(state["side"])
    }

    @Test fun queueActionErrorSurvivesRefreshAndNavigationUntilDismissed() {
        val snapshot = fixture<RunSnapshot>("expected/snapshot")
        val store = AgentConversationStore()
        store.update("side") { it.withActionError("会话操作未完成：forbidden") }
        store.update("side") { it.withRunSnapshot(snapshot, "model") }
        store.update("other") { it.withActionError("网络连接中断") }
        val refreshed = store.update("side") { it.withRunSnapshot(snapshot.copy(queue = emptyList()), "model") }
        assertTrue(refreshed.queuedMessages.isEmpty())
        assertEquals("当前设备无权执行此操作", refreshed.streamError)
        store.update("side") { it.copy(streamError = null) }
        assertNull(store.update("side") { it.withRunSnapshot(snapshot, "model") }.streamError)
    }

    @Test fun bootReprobeDropsStaleRunsAndRevisionsAcrossSessions() {
        val old = TukaCapabilitiesResponse(instanceId = "fixture", bootId = "boot")
        val next = old.copy(bootId = "next")
        assertFalse(old.changedBoot(old))
        assertFalse(old.changedBoot(null))
        assertTrue(old.changedBoot(next))
        assertTrue(old.changedBoot(old.copy(instanceId = "new")))
        val snapshot = fixture<RunSnapshot>("expected/snapshot").copy(
            active = SessionAttempt("r", "manual_compaction", "running"),
        )
        val store = AgentConversationStore()
        val state = SessionRunState()
        assertTrue(state.apply(snapshot, old.instanceId, old.bootId))
        listOf("side", "main").forEach { id ->
            store.update(id) { it.withRunSnapshot(snapshot, "m") }
            assertTrue(store.get(id).running)
            assertTrue(store.get(id).compacting)
            assertTrue(store.get(id).queuedMessages.isNotEmpty())
        }
        store.resetRuns()
        state.clear()
        assertFalse(state.apply(snapshot, next.instanceId, next.bootId))
        assertTrue(state.apply(snapshot.copy(bootId = next.bootId, revision = 1), next.instanceId, next.bootId))
        for (id in listOf("side", "main")) {
            assertFalse(store.get(id).running)
            assertFalse(store.get(id).compacting)
            assertTrue(store.get(id).queuedMessages.isEmpty())
        }
    }

    @Test fun optimisticMessageIsDeduplicatedForEitherCommitOrderAndQueueReceipt() {
        val input = AgentEvent(id = "local-1", author = "user", local = true, parts = listOf(AgentPart("text", text = "你好")))
        val server = input.copy(id = "e1", local = false)
        val view = ConversationView(events = listOf(input), optimisticItemId = "item")
        val confirmed = view.confirmInput("e1")
        assertEquals(listOf(server), mergeIncomingEvent(confirmed.events, server))
        assertEquals(listOf(server), view.copy(events = listOf(input, server)).confirmInput("e1").events)
        val delivered = view.copy(events = mergeIncomingEvent(view.events, server)).confirmInput("e1")
        assertEquals(listOf(server), delivered.events)
        assertNull(delivered.optimisticItemId)
        val queued = view.withRunSnapshot(fixture("expected/snapshot"), "model")
        assertTrue(queued.events.isEmpty())
        assertEquals("item", queued.queuedMessages.single().localId)
    }

    @Test fun runningSnapshotConfirmsOnlyTheMatchingSubmissionBeforeItsStreamArrives() {
        val local = AgentEvent(id = "local-1", author = "user", local = true, parts = listOf(AgentPart("text", text = "hold")))
        val view = ConversationView(events = listOf(local), optimisticItemId = "mine")
        val active = SessionAttempt("r", "message", "running", itemId = "mine", committedEventId = "e1")
        val running = fixture<RunSnapshot>("expected/snapshot").copy(queue = emptyList(), active = active)
        val expected = listOf(local.copy(id = "e1", local = false))
        val updated = view.withRunSnapshot(running, "model")
        assertEquals(expected, updated.events)
        assertNull(updated.optimisticItemId)
        assertEquals(expected, updated.confirmInput("e1", "mine").events)
        assertEquals(expected, view.confirmSubmittedInput(active).events)
        assertEquals(view, view.confirmSubmittedInput(active.copy(committedEventId = null)))
        assertEquals(view, view.confirmSubmittedInput(active.copy(itemId = "other")))
        assertEquals(view, view.confirmInput("theirs", "other"))
    }

    @Test fun resetOnSameRunWaitsForHistoryAndSuccessorStartsWithFreshStream() {
        val running = fixture<RunSnapshot>("expected/snapshot").copy(active = SessionAttempt("r", "message", "running"))
        val frame = RunStreamEvent.Session("side", "boot", "r", 2)
        assertTrue(running.matches(frame))
        assertFalse(running.matches(frame.copy(historyEpoch = 1)))
        assertFalse(running.matches(frame.copy(bootId = "stale")))
        assertFalse(running.matches(frame.copy(runId = "another")))
        assertEquals(RunSyncSource.POLL, running.nextSyncSource(running, reset = false))
        assertEquals(RunSyncSource.HISTORY, running.copy(revision = 15).nextSyncSource(running, reset = true))
        assertEquals(RunSyncSource.STREAM, running.copy(active = SessionAttempt("r2", "message", "running")).nextSyncSource(running, reset = true))
        assertEquals(RunSyncSource.STREAM, running.copy(bootId = "next").nextSyncSource(running, reset = true))
    }

    @Test fun actionsArePerRowAndHiddenInputIsNeverEditable() {
        val snapshot = fixture<RunSnapshot>("expected/snapshot")
        val first = snapshot.queue.single().copy(allowedActions = listOf("remove"))
        val second = first.copy(itemId = "q2", input = QueueInput("hello"), allowedActions = listOf("edit", "send_now", "remove"))
        val paused = snapshot.copy(queue = listOf(first, second))
        assertEquals(setOf("remove"), paused.queueActions(first))
        assertEquals(setOf("edit", "send_now", "remove"), paused.queueActions(second))
        val active = paused.copy(active = SessionAttempt("r", "message", "running", canSteer = true))
        val steer = second.copy(allowedActions = listOf("convert_to_steer", "edit", "remove"))
        assertTrue("convert_to_steer" in active.queueActions(steer))
        val imageOnly = steer.copy(input = QueueInput(images = listOf(QueueAttachment("x.png", "image/png", "url"))))
        assertTrue("convert_to_steer" in active.queueActions(imageOnly))
        assertFalse("convert_to_steer" in active.queueActions(imageOnly.copy(allowedActions = listOf("remove"))))
        assertFalse("convert_to_steer" in active.queueActions(steer.copy(input = QueueInput("x", mode = "plan"))))
        assertFalse("convert_to_steer" in active.copy(questionId = "q").queueActions(steer))
        val hidden = steer.copy(origin = "feishu", input = null)
        assertEquals("来自飞书/微信的排队消息（正文已隐藏）", hidden.preview)
        assertEquals(setOf("remove"), active.queueActions(hidden))
        val review = steer.copy(state = "needs_review")
        assertTrue(active.queueActions(review).isEmpty())
        assertEquals(setOf("resolve_review"), active.queueActions(review.copy(allowedActions = listOf("resolve_review"))))
        assertEquals(setOf("resolve_review"), active.queueActions(review.copy(allowedActions = emptyList())))
        assertTrue(active.queueActions(steer.copy(state = "converting")).isEmpty())
        val legacy = second.copy(allowedActions = emptyList())
        assertEquals(setOf("remove"), active.queueActions(legacy))
        assertFalse("send_now" in paused.copy(gate = "waiting_for_user").queueActions(legacy))
        assertFalse("send_now" in paused.copy(queue = listOf(first.copy(state = "editing"), legacy)).queueActions(legacy))
    }

    @Test fun directSteerRequiresUploadedAttachmentsAndCurrentPermission() {
        val snapshot = fixture<RunSnapshot>("expected/snapshot").copy(
            active = SessionAttempt("r", "message", "running", canSteer = true), allowedActions = listOf("steer"),
        )
        val ui = AgentUiState(runSnapshot = snapshot, activeSessionId = snapshot.sessionId, running = true)
        assertTrue(ui.canSteer)
        assertFalse(ui.copy(imageUploadsInProgress = 1).canSteer)
        val attached = ui.copy(pendingFiles = listOf(PendingAgentFile("id", "x", "text/plain", "url", 10)))
        assertFalse(attached.canSteer) // Old servers silently ignore attachment fields.
        val supported = attached.copy(capabilities = TukaCapabilitiesResponse(
            features = TukaCapabilitiesFeatures(steerAttachmentsV1 = true),
        ))
        assertTrue(supported.canSteer)
        assertFalse(supported.copy(imageUploadsInProgress = 1).canSteer)
        assertTrue(validSteerText("", supported.hasSteerAttachments))
        assertFalse(validSteerText("", ui.hasSteerAttachments))
        assertFalse(validSteerText("/plan", supported.hasSteerAttachments))
        assertFalse(ui.copy(runSnapshot = snapshot.copy(allowedActions = listOf("stop"))).canSteer)
        assertFalse(ui.copy(runSnapshot = snapshot.copy(active = snapshot.active!!.copy(canSteer = false))).canSteer)
        assertTrue(validSteerText("先检查单测"))
        assertFalse(validSteerText("  /plan\n新计划"))
        assertFalse(validSteerText("/approve"))
        assertFalse(validSteerText("字".repeat(22000)))
    }

    @Test fun editWaitsForVersionAdvanceAndMatchingRow() {
        val snapshot = fixture<RunSnapshot>("expected/snapshot")
        val previous = snapshot.queue.single()
        val editing = previous.copy(state = "editing", allowedActions = listOf("save_edit", "abort_edit"))
        assertFalse(snapshot.copy(queue = listOf(editing)).hasEditLeaseFor(previous))
        val leased = editing.copy(itemVersion = previous.itemVersion + 1)
        assertTrue(snapshot.copy(queue = listOf(leased)).hasEditLeaseFor(previous))
        assertFalse(snapshot.copy(queue = listOf(leased.copy(itemId = "other"))).hasEditLeaseFor(previous))
        assertFalse(snapshot.copy(queue = listOf(leased.copy(input = null))).hasEditLeaseFor(previous))
        assertFalse(snapshot.copy(queue = emptyList()).hasEditLeaseFor(previous))
    }
}
