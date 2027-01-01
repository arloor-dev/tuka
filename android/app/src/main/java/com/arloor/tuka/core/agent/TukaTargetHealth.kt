package com.arloor.tuka.core.agent

import com.arloor.tuka.core.network.ApiException
import java.io.IOException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update

enum class TukaConnectionState {
    CHECKING,
    ONLINE,
    OFFLINE,
    AUTH_ERROR,
}

data class TukaTargetHealth(
    val targetId: String,
    val targetKey: String,
    val state: TukaConnectionState,
    val message: String? = null,
    val capabilities: TukaCapabilitiesResponse? = null,
    val latencyMs: Long? = null,
    val checkedAtMs: Long? = null,
    val consecutiveFailures: Int = 0,
    val directManagerAuth: Boolean = false,
    val instanceId: String = capabilities?.instanceId.orEmpty(),
)

fun tukaTargetHealthKey(target: TukaTarget): String =
    "${target.id}|${target.baseUrl}|${target.token}"

const val MAX_AUTO_SESSION_RETRIES = 2
const val ONLINE_HEALTH_CHECK_INTERVAL_MS = 20_000L
const val FOREGROUND_HEALTH_RECHECK_MIN_AGE_MS = 5_000L
const val GLOBAL_SSE_READ_TIMEOUT_SECONDS = 55L

fun shouldRefreshOnlineHealth(
    lastCheckedAtMs: Long?,
    nowMs: Long = System.currentTimeMillis(),
    minAgeMs: Long = FOREGROUND_HEALTH_RECHECK_MIN_AGE_MS,
): Boolean {
    if (lastCheckedAtMs == null) return true
    val ageMs = nowMs - lastCheckedAtMs
    return ageMs < 0L || ageMs >= minAgeMs
}

fun nextOnlineHealthCheckDelayMs(
    lastCheckedAtMs: Long?,
    nowMs: Long = System.currentTimeMillis(),
    intervalMs: Long = ONLINE_HEALTH_CHECK_INTERVAL_MS,
): Long {
    if (lastCheckedAtMs == null) return intervalMs
    val ageMs = nowMs - lastCheckedAtMs
    if (ageMs < 0L) return intervalMs
    return (intervalMs - ageMs).coerceIn(1_000L, intervalMs)
}

fun computeHealthRetryDelayMs(consecutiveFailures: Int): Long = when {
    consecutiveFailures <= 1 -> 5_000L
    consecutiveFailures == 2 -> 10_000L
    consecutiveFailures == 3 -> 20_000L
    else -> 30_000L
}

fun computeSessionRetryDelayMs(attempt: Int): Long = when (attempt) {
    0 -> 1_200L
    1 -> 2_800L
    else -> 0L
}

fun isConnectivityApiError(error: Throwable): Boolean {
    if (error is CancellationException) return false
    val api = error as? ApiException
    if (api != null) {
        val code = api.statusCode
        if (code == 502 || code == 503 || code == 504) return true
        if (code != null && code in 400..499) return false
        if (api.cause is IOException) return true
        val msg = api.message.orEmpty().lowercase()
        return msg.contains("网络") ||
            msg.contains("超时") ||
            msg.contains("无法连接") ||
            msg.contains("timeout") ||
            msg.contains("failed to connect")
    }
    return error is IOException
}

class TukaTargetHealthRegistry {
    private val _healthByTargetId = MutableStateFlow<Map<String, TukaTargetHealth>>(emptyMap())
    val healthByTargetId: StateFlow<Map<String, TukaTargetHealth>> = _healthByTargetId.asStateFlow()

    fun get(target: TukaTarget): TukaTargetHealth? {
        val key = tukaTargetHealthKey(target)
        val entry = _healthByTargetId.value[target.id] ?: return null
        return entry.takeIf { it.targetKey == key }
    }

    fun markChecking(target: TukaTarget): TukaTargetHealth {
        val key = tukaTargetHealthKey(target)
        val prev = get(target)
        val next = TukaTargetHealth(
            targetId = target.id,
            targetKey = key,
            state = TukaConnectionState.CHECKING,
            message = prev?.message,
            capabilities = prev?.capabilities,
            directManagerAuth = prev?.directManagerAuth == true,
            instanceId = prev?.instanceId.orEmpty(),
            latencyMs = prev?.latencyMs,
            checkedAtMs = prev?.checkedAtMs,
            consecutiveFailures = prev?.consecutiveFailures ?: 0,
        )
        _healthByTargetId.update { it + (target.id to next) }
        return next
    }

    fun recordOnline(
        target: TukaTarget,
        capabilities: TukaCapabilitiesResponse? = null,
        latencyMs: Long? = null,
        nowMs: Long = System.currentTimeMillis(),
        directManagerAuth: Boolean? = null,
    ): TukaTargetHealth {
        val key = tukaTargetHealthKey(target)
        val prev = get(target)
        val next = TukaTargetHealth(
            targetId = target.id,
            targetKey = key,
            state = TukaConnectionState.ONLINE,
            message = null,
            capabilities = capabilities ?: prev?.capabilities,
            directManagerAuth = directManagerAuth ?: (prev?.directManagerAuth == true),
            instanceId = capabilities?.instanceId ?: prev?.instanceId.orEmpty(),
            latencyMs = latencyMs ?: prev?.latencyMs,
            checkedAtMs = nowMs,
            consecutiveFailures = 0,
        )
        _healthByTargetId.update { it + (target.id to next) }
        return next
    }

    fun recordFailure(
        target: TukaTarget,
        state: TukaConnectionState,
        message: String?,
        latencyMs: Long? = null,
        nowMs: Long = System.currentTimeMillis(),
    ): TukaTargetHealth {
        val key = tukaTargetHealthKey(target)
        val prev = get(target)
        val failures = if (state == TukaConnectionState.OFFLINE) {
            (prev?.consecutiveFailures ?: 0) + 1
        } else {
            0
        }
        val next = TukaTargetHealth(
            targetId = target.id,
            targetKey = key,
            state = state,
            message = message,
            capabilities = null,
            instanceId = prev?.instanceId.orEmpty(),
            latencyMs = latencyMs,
            checkedAtMs = nowMs,
            consecutiveFailures = failures,
        )
        _healthByTargetId.update { it + (target.id to next) }
        return next
    }
}

internal fun TukaTarget.authorization(manager: Boolean): String {
    val scheme = if (manager && !isRelayTarget) "Tuka-Instance" else "Bearer"
    val token = resolveBearerToken() ?: throw ApiException("尚未配置有效的 Tuka 连接凭据")
    return "$scheme $token"
}

internal fun okhttp3.Request.Builder.expectInstance(health: TukaTargetHealth?) = apply {
    health?.instanceId?.takeIf { it.isNotBlank() }?.let { header("Tuka-Expected-Instance", it) }
}
