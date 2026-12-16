package com.anonymous.stocknative.nativeapp.core.agent

import com.anonymous.stocknative.nativeapp.core.network.ApiException
import java.io.IOException
import java.net.SocketTimeoutException
import kotlinx.coroutines.CancellationException
import kotlinx.serialization.json.Json
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class TukaTargetHealthTest {
    private val token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    private val targetA = TukaTarget(
        id = "desktop-a",
        name = "桌面 A",
        baseUrl = "https://a.example.com",
        token = token,
        isBuiltIn = false,
    )

    @Test
    fun `health retry backoff grows exponentially and caps at 30s`() {
        assertEquals(5_000L, computeHealthRetryDelayMs(0))
        assertEquals(5_000L, computeHealthRetryDelayMs(1))
        assertEquals(10_000L, computeHealthRetryDelayMs(2))
        assertEquals(20_000L, computeHealthRetryDelayMs(3))
        assertEquals(30_000L, computeHealthRetryDelayMs(4))
        assertEquals(30_000L, computeHealthRetryDelayMs(10))
    }

    @Test
    fun `session retry schedule is bounded`() {
        assertEquals(1_200L, computeSessionRetryDelayMs(0))
        assertEquals(2_800L, computeSessionRetryDelayMs(1))
        assertEquals(0L, computeSessionRetryDelayMs(2))
    }

    @Test
    fun `connectivity error classifier distinguishes network failures from auth and cancellation`() {
        assertTrue(isConnectivityApiError(IOException("connection refused")))
        assertTrue(isConnectivityApiError(SocketTimeoutException("timeout")))
        assertTrue(isConnectivityApiError(ApiException("Bad Gateway", statusCode = 502)))
        assertTrue(isConnectivityApiError(ApiException("Service Unavailable", statusCode = 503)))
        assertTrue(isConnectivityApiError(ApiException("Gateway Timeout", statusCode = 504)))
        assertTrue(isConnectivityApiError(ApiException("连接目标 Tuka 超时", cause = SocketTimeoutException())))

        assertFalse(isConnectivityApiError(CancellationException("switched target")))
        assertFalse(isConnectivityApiError(ApiException("Unauthorized", statusCode = 401)))
        assertFalse(isConnectivityApiError(ApiException("Forbidden", statusCode = 403)))
        assertFalse(isConnectivityApiError(ApiException("Not Found", statusCode = 404)))
    }

    @Test
    fun `health registry tracks consecutive failures, resets on online, and invalidates on config change`() {
        val registry = TukaTargetHealthRegistry()
        assertNull(registry.get(targetA))

        val checking = registry.markChecking(targetA)
        assertEquals(TukaConnectionState.CHECKING, checking.state)
        assertEquals(0, checking.consecutiveFailures)

        val fail1 = registry.recordFailure(targetA, TukaConnectionState.OFFLINE, "timeout")
        assertEquals(TukaConnectionState.OFFLINE, fail1.state)
        assertEquals(1, fail1.consecutiveFailures)

        val fail2 = registry.recordFailure(targetA, TukaConnectionState.OFFLINE, "timeout again")
        assertEquals(2, fail2.consecutiveFailures)

        val online = registry.recordOnline(
            targetA,
            capabilities = TukaCapabilitiesResponse(app = "tuka", version = "1.0", mode = "desktop"),
            latencyMs = 42L,
        )
        assertEquals(TukaConnectionState.ONLINE, online.state)
        assertEquals(0, online.consecutiveFailures)
        assertEquals(42L, online.latencyMs)
        assertNotNull(registry.get(targetA))

        // Changing target URL invalidates the cached health entry for the same target ID.
        val modified = targetA.copy(baseUrl = "https://b.example.com")
        assertNull(registry.get(modified))
    }

    @Test
    fun `shouldRefreshOnlineHealth respects min age and handles missing or clock rollback`() {
        assertTrue(shouldRefreshOnlineHealth(lastCheckedAtMs = null, nowMs = 10_000L, minAgeMs = 5_000L))
        assertFalse(shouldRefreshOnlineHealth(lastCheckedAtMs = 8_000L, nowMs = 10_000L, minAgeMs = 5_000L))
        assertFalse(shouldRefreshOnlineHealth(lastCheckedAtMs = 5_001L, nowMs = 10_000L, minAgeMs = 5_000L))
        assertTrue(shouldRefreshOnlineHealth(lastCheckedAtMs = 5_000L, nowMs = 10_000L, minAgeMs = 5_000L))
        assertTrue(shouldRefreshOnlineHealth(lastCheckedAtMs = 12_000L, nowMs = 10_000L, minAgeMs = 5_000L))
    }

    @Test
    fun `nextOnlineHealthCheckDelayMs waits remaining window and clamps floor`() {
        assertEquals(20_000L, nextOnlineHealthCheckDelayMs(lastCheckedAtMs = null, nowMs = 50_000L, intervalMs = 20_000L))
        assertEquals(15_000L, nextOnlineHealthCheckDelayMs(lastCheckedAtMs = 45_000L, nowMs = 50_000L, intervalMs = 20_000L))
        assertEquals(1_000L, nextOnlineHealthCheckDelayMs(lastCheckedAtMs = 20_000L, nowMs = 50_000L, intervalMs = 20_000L))
        assertEquals(1_000L, nextOnlineHealthCheckDelayMs(lastCheckedAtMs = 30_500L, nowMs = 50_000L, intervalMs = 20_000L))
        assertEquals(20_000L, nextOnlineHealthCheckDelayMs(lastCheckedAtMs = 60_000L, nowMs = 50_000L, intervalMs = 20_000L))
    }

    @Test
    fun `error message parses nested error objects without leaking serialization exceptions`() {
        val json = Json
        assertEquals(
            "目标 Tuka 实例离线",
            parseTukaErrorMessage(
                json,
                """{"error":{"code":"instance_offline","message":"tunnel instance offline"}}""",
                503,
            ),
        )
        assertEquals("bad gateway", parseTukaErrorMessage(json, """{"error":"bad gateway"}""", 502))
        assertEquals(
            "Tuka Token 无效或已过期（401）",
            parseTukaErrorMessage(json, """{"error":{"code":"unauthorized"}}""", 401),
        )
        assertEquals(
            "请求失败(503)",
            parseTukaErrorMessage(json, "<html>service unavailable</html>", 503),
        )
    }
}
