package com.arloor.tuka.feature.agent

import com.arloor.tuka.core.agent.RunSnapshot
import com.arloor.tuka.core.agent.RunStreamEvent
import com.arloor.tuka.core.agent.QueueItem
import com.arloor.tuka.core.agent.SessionAttempt
import com.arloor.tuka.core.agent.TukaCapabilitiesResponse

// Preserve unaccepted local rows across refreshes. An observed daemon row
// must never turn into a local sender on downgrade.
internal fun List<QueuedAgentMessage>.parkLegacy(): List<QueuedAgentMessage> =
    filterNot { it.sharedItem }.map {
        if (it.importOperation != null) it else it.copy(
            importOperation = java.util.UUID.randomUUID().toString(),
            importIssued = System.currentTimeMillis(),
            isEditing = false,
        )
    }

// An observed boot change discards old transient state, never the daemon FIFO.
internal class SessionRunState {
    private val states = mutableMapOf<String, RunSnapshot>()
    operator fun get(sid: String?) = states[sid]
    fun clear() = states.clear()
    fun apply(snapshot: RunSnapshot, instance: String, boot: String): Boolean {
        if (instance.isNotEmpty() && instance != snapshot.instanceId || boot.isNotEmpty() && boot != snapshot.bootId) return false
        val previous = states[snapshot.sessionId]
        if (previous != null && (snapshot.historyEpoch < previous.historyEpoch || snapshot.revision < previous.revision)) return false
        states[snapshot.sessionId] = snapshot
        return true
    }
}

internal fun AgentUiState.selectRunSession(sessionId: String?, snapshot: RunSnapshot?, sideParent: String?) =
    copy(
        activeSessionId = sessionId,
        mainSession = sessionSummary(sideParent ?: snapshot?.parentSessionId ?: sessionId),
        runSnapshot = snapshot,
        sideParent = sideParent ?: snapshot?.parentSessionId,
        sideChatTitle = null,
        sideChatForkTurnCount = 0,
        sides = emptyList(),
        sidesLoading = false,
        pendingEditId = null,
        editingQueuedItemId = null,
        steering = false,
    )

internal fun AgentUiState.withRunSnapshot(snapshot: RunSnapshot) =
    withRemoteRun(snapshot.sessionId, snapshot.active != null).copy(
        runSnapshot = snapshot,
        sideParent = snapshot.parentSessionId ?: sideParent,
        editingQueuedItemId = editingQueuedItemId?.takeIf { id ->
            snapshot.queue.any { it.itemId == id && it.state == "editing" }
        },
    )

internal fun ConversationView.withActionError(message: String) =
    copy(streamError = formatQueueErrorCode(message.removePrefix("会话操作未完成：")))

internal fun ConversationView.withRunSnapshot(snapshot: RunSnapshot, model: String): ConversationView {
    val rows = snapshot.queue.map { item ->
        val input = item.input
        QueuedAgentMessage(
            item.itemId, input?.message.orEmpty(), input?.mode,
            input?.images.orEmpty().map { PendingAgentImage(it.url, it.name, it.mimeType, it.url, 0, uri = it.url) },
            input?.files.orEmpty().map { PendingAgentFile(it.url, it.name, it.mimeType, it.url, 0, uri = it.url) },
            model, input?.chatModel, isEditing = item.state == "editing", sharedItem = true,
        )
    }
    val queued = optimisticItemId != null && rows.any { it.localId == optimisticItemId }
    return copy(
        events = if (queued) events.filterNot { it.local } else events,
        optimisticItemId = if (queued) null else optimisticItemId,
        compacting = snapshot.active?.kind == "manual_compaction",
        running = snapshot.active != null,
        backgroundSyncing = snapshot.active != null,
        queuedMessages = queuedMessages.parkLegacy() + rows,
    ).confirmSubmittedInput(snapshot.active)
}

internal fun RunSnapshot.queueActions(item: QueueItem): Set<String> {
    if (gate == "mutating" || gate == "deleted") return emptySet()
    if (item.state == "needs_review") {
        return if (item.allowedActions.isEmpty() || "resolve_review" in item.allowedActions) setOf("resolve_review") else emptySet()
    }
    if (item.state !in setOf("queued", "blocked")) return emptySet()
    val actions = item.allowedActions.toMutableSet()
    // Legacy snapshots carry no caller identity. Never infer edit or steer permission from origin.
    if (actions.isEmpty()) {
        actions += "remove"
        if (item.state == "blocked" && item.errorCode == "lease_expired" && item.origin == "client") {
            actions += "take_over"
        }
        if (item.state == "blocked" && item.errorCode !in setOf("lease_expired", "model_switch_context_exceeded")) {
            actions += "retry_blocked"
        }
        if (item.state == "queued" && active == null && gate == "ready" && questionId.isNullOrBlank() &&
            queue.takeWhile { it.itemId != item.itemId }.all { it.state == "queued" }
        ) actions += "send_now"
    }
    if (item.origin != "client" || item.input == null) actions.removeAll(setOf("edit", "convert_to_steer", "retry_previous_model"))
    if (item.state != "queued" || active != null || gate != "ready" || !questionId.isNullOrBlank()) actions.remove("send_now")
    if (item.state != "queued" || active?.canSteer != true || !questionId.isNullOrBlank() ||
        gate != "ready" || item.input == null || item.input.mode == "plan" ||
        !validSteerText(item.input.message, item.input.images.isNotEmpty() || item.input.files.isNotEmpty())
    ) actions.remove("convert_to_steer")
    return actions
}

internal fun RunSnapshot.hasEditLeaseFor(previous: QueueItem): Boolean = queue.any {
    it.itemId == previous.itemId && it.itemVersion > previous.itemVersion && it.state == "editing" &&
        it.origin == "client" && it.input != null &&
        (it.allowedActions.isEmpty() || "save_edit" in it.allowedActions && "abort_edit" in it.allowedActions)
}

internal fun validSteerText(text: String, hasAttachments: Boolean = false): Boolean =
    (text.isNotBlank() || hasAttachments) && '\u0000' !in text &&
    text.trim().takeWhile { !it.isWhitespace() } !in setOf("/plan", "/approve", "/keep") &&
    text.toByteArray().size <= 65536

internal val AgentUiState.hasSteerAttachments: Boolean
    get() = pendingImages.isNotEmpty() || pendingFiles.isNotEmpty()

internal val AgentUiState.canSteer: Boolean
    get() = runSnapshot?.let {
        it.sessionId == activeSessionId && it.active?.canSteer == true && it.questionId.isNullOrBlank() && it.gate == "ready" &&
            (it.allowedActions.isEmpty() || "steer" in it.allowedActions)
    } == true && pendingQuestion == null && !compacting && !isSubmitting && !steering &&
        imageUploadsInProgress == 0 && (!hasSteerAttachments || capabilities?.features?.steerAttachmentsV1 == true)

// The HTTP reply and the first running snapshot can arrive in either order.
// Only bind the local bubble once both identify the same FIFO item.
internal fun ConversationView.confirmSubmittedInput(active: SessionAttempt?): ConversationView {
    if (active == null || active.itemId.isNullOrBlank() || active.committedEventId.isNullOrBlank()) return this
    return confirmInput(active.committedEventId, active.itemId)
}

internal fun ConversationView.confirmInput(eventId: String, itemId: String? = null): ConversationView {
    if (!itemId.isNullOrBlank() && itemId != optimisticItemId) return this
    val local = events.indexOfLast { it.local && it.isUser }
    if (local < 0) {
        // History or an SSE user event may already have replaced the local row.
        return if (optimisticItemId != null && events.any { it.id == eventId && it.isUser }) {
            copy(optimisticItemId = null)
        } else this
    }
    val updated = events.toMutableList()
    if (events.any { it.id == eventId }) updated.removeAt(local)
    else updated[local] = updated[local].copy(id = eventId, local = false)
    return copy(events = updated, optimisticItemId = null)
}

internal fun TukaCapabilitiesResponse.changedBoot(
    next: TukaCapabilitiesResponse?,
) = next != null && (bootId != next.bootId || instanceId != next.instanceId)

internal fun RunSnapshot.sameRun(other: RunSnapshot): Boolean =
    instanceId == other.instanceId && sessionId == other.sessionId && bootId == other.bootId &&
        historyEpoch == other.historyEpoch && active?.runId == other.active?.runId

// After reconciliation, a reset run may no longer have its first page in memory.
internal enum class RunSyncSource { STREAM, POLL, HISTORY }

internal fun RunSnapshot.nextSyncSource(previous: RunSnapshot, reset: Boolean): RunSyncSource = when {
    !sameRun(previous) -> RunSyncSource.STREAM
    reset -> RunSyncSource.HISTORY
    else -> RunSyncSource.POLL
}

internal fun RunSnapshot.matches(frame: RunStreamEvent.Session) =
    frame.runId == active?.runId && frame.bootId == bootId &&
        frame.historyEpoch == historyEpoch && frame.sessionId == sessionId
