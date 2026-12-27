package com.arloor.tuka.feature.agent

import com.arloor.tuka.core.agent.RunSnapshot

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
