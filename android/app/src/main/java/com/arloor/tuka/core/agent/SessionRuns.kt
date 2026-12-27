package com.arloor.tuka.core.agent

import kotlinx.serialization.Serializable

@Serializable data class SessionAttempt(val runId: String, val kind: String, val phase: String, val canSteer: Boolean = false)
@Serializable data class QueueAttachment(val name: String = "", val mimeType: String = "", val url: String = "")
@Serializable data class QueueInput(
    val message: String = "", val mode: String? = null, val chatModel: AgentChatModel? = null,
    val images: List<QueueAttachment> = emptyList(), val files: List<QueueAttachment> = emptyList(),
)
@Serializable data class QueueItem(
    val itemId: String, val itemVersion: Long, val state: String, val input: QueueInput? = null,
    val origin: String = "client", val errorCode: String = "", val previousModel: String = "",
)
@Serializable data class RunError(val runId: String, val code: String)
@Serializable data class RunSnapshot(
    val sessionId: String, val questionId: String? = null, val instanceId: String = "", val bootId: String, val revision: Long,
    val historyEpoch: Long, val gate: String, val pauseReason: String = "", val active: SessionAttempt? = null,
    val queue: List<QueueItem> = emptyList(), val parentSessionId: String? = null,
    val lastRunError: RunError? = null,
)
@Serializable data class OperationReceipt(val sessionId: String, val operationId: String, val state: String, val runId: String? = null, val sessionReady: Boolean = false)
@Serializable data class SideChatListItem(val id: String, val title: String, val parentSessionId: String,
    val unread: Boolean = false, val running: Boolean = false, val queueDepth: Int = 0,
    val pauseReason: String = "", val revision: Long = 0, val historyEpoch: Long = 0,
    val forkTurnCount: Int = 0, val updatedAt: String = "")
@Serializable data class SideChatResult(val sideChats: List<SideChatListItem> = emptyList(), val sideChat: SideChatListItem? = null)
@Serializable data class SideChatInfo(val parentSessionId: String, val forkTurnCount: Int = 0)
