package com.arloor.tuka.feature.agent

import com.arloor.tuka.core.agent.MAX_AUTO_SESSION_RETRIES
import com.arloor.tuka.core.agent.TukaTarget
import com.arloor.tuka.core.agent.computeSessionRetryDelayMs
import com.arloor.tuka.core.agent.isConnectivityApiError
import com.arloor.tuka.core.network.ApiException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay

// An adopted draft may gain a session ID without opening a new conversation.
// The parent also distinguishes a side chat from a main chat with the same ID.
internal data class ChatReadKey(
    val target: TukaTarget,
    val sessionId: String?,
    val parent: String?,
    val epoch: Long,
    val provider: String? = null,
)

internal fun AgentUiState.chatReadKey(target: TukaTarget = activeTarget, provider: String? = null) =
    ChatReadKey(target, activeSessionId, sideParent, conversationEpoch, provider)

internal data class SessionPageKey(
    val target: TukaTarget,
    val query: String,
    val starredOnly: Boolean,
    val cursor: String? = null,
    val limit: Int = 20,
)

// Retry only the page GET, not the whole screen (or any mutation). Target/boot,
// filter and connection changes cancel the owning job, including its delay.
internal suspend fun <T> readSessionPage(read: suspend () -> T): Result<T> {
    var attempt = 0
    while (true) {
        try {
            return Result.success(read())
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (error: Exception) {
            val status = (error as? ApiException)?.statusCode ?: 0
            if (attempt >= MAX_AUTO_SESSION_RETRIES ||
                (status !in 500..599 && !isConnectivityApiError(error))
            ) return Result.failure(error)
            delay(computeSessionRetryDelayMs(attempt++))
        }
    }
}
