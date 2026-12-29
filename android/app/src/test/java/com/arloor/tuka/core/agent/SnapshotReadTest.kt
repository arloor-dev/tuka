package com.arloor.tuka.core.agent

import com.arloor.tuka.core.network.ApiException
import java.io.IOException
import java.io.InputStream
import java.security.cert.CertificateException
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import javax.net.ssl.SSLHandshakeException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.Json
import okhttp3.OkHttpClient
import okhttp3.Protocol
import okhttp3.Request
import okhttp3.Response
import okhttp3.ResponseBody.Companion.asResponseBody
import okhttp3.ResponseBody.Companion.toResponseBody
import okio.buffer
import okio.source
import org.junit.After
import org.junit.Assert.*
import org.junit.Test

class SnapshotReadTest {
    private val target = TukaTarget("test", "test", "https://fixture.invalid", "x".repeat(40))
    private val targets = MutableStateFlow(TukaTargetState(listOf(target)))
    private val calls = CopyOnWriteArrayList<Request>()
    private val started = CompletableDeferred<Unit>()
    private val release = CountDownLatch(1)
    private val client = OkHttpClient.Builder().addInterceptor { chain ->
        val request = chain.request()
        calls.add(request)
        val path = request.url.encodedPath.removePrefix("/api/chat/")
        val first = calls.count { it.url == request.url } == 1
        var body = "{}"
        val code = when (path) {
            "sessions/slow" -> {
                if (first) {
                    started.complete(Unit)
                    if (!release.await(5, TimeUnit.SECONDS)) throw IOException("timed out")
                    throw IOException("https://tuka.invalid:50000/private")
                }
                body = """{"running":true}"""
                200
            }
            "sessions/main/subagent-sessions/child" -> if (first) 502 else 200
            "sessions/truncated" -> 200
            "sessions/truncated-denied" -> 403
            "sessions/offline" -> throw IOException("https://tuka.invalid:50000/private")
            "sessions/cert" -> throw SSLHandshakeException("failed").apply { initCause(CertificateException()) }
            "sessions/denied" -> 403
            "sessions/malformed" -> { body = "{"; 200 }
            "projects" -> { started.complete(Unit); 503 }
            else -> 503
        }
        val responseBody = if (first && path.startsWith("sessions/truncated")) {
            object : InputStream() {
                override fun read(): Int = throw IOException("connection reset after headers")
            }.source().buffer().asResponseBody()
        } else body.toResponseBody()
        Response.Builder().request(request).protocol(Protocol.HTTP_1_1).code(code)
            .message("fixture").body(responseBody).build()
    }.build()
    private val repo = AgentRepository(client, Json, targets)

    @After fun close() {
        release.countDown()
        client.dispatcher.executorService.shutdown()
    }

    @Test fun independentReadsOverlapAndRecoverOnce() = runBlocking {
        withTimeout(5000) {
            val slow = async { repo.getSession("slow") }
            started.await()
            try {
                assertFalse(repo.getSubagentSession(target, "main", "child").running)
                assertFalse(slow.isCompleted)
            } finally {
                release.countDown()
            }
            assertTrue(slow.await().running)
            assertEquals(listOf("slow", "child", "child", "slow"), calls.map { it.url.pathSegments.last() })
        }
    }

    @Test fun bodyReadFailureRetriesSuccessButNotForbidden() = runBlocking {
        assertFalse(repo.getSession("truncated").running)
        assertEquals(2, calls.size)
        val denied = runCatching { repo.getSession("truncated-denied") }.exceptionOrNull() as ApiException
        assertEquals(403, denied.statusCode)
        assertEquals(3, calls.size)
    }

    @Test fun errorsAreBoundedAndDoNotExposeTransportUrls() = runBlocking {
        val failure = runCatching { repo.getSession("offline") }.exceptionOrNull()!!
        assertTrue(failure is ApiException && failure.cause is IOException)
        assertFalse(failure.message.orEmpty().contains("tuka.invalid"))
        assertEquals(2, calls.size)
        assertTrue(runCatching { repo.getSession("cert") }.isFailure)
        assertTrue(runCatching { repo.getSession("malformed") }.isFailure)
        val denied = runCatching { repo.getSession("denied") }.exceptionOrNull() as ApiException
        assertEquals(403, denied.statusCode)
        assertEquals(5, calls.size)
    }

    @Test fun noReplayOfMutationCursorProbeOrAlreadyRetriedList() = runBlocking {
        assertTrue(runCatching { repo.renameSession("s", "title") }.isFailure)
        assertTrue(runCatching { repo.getRunEvents("s", 1) }.isFailure)
        assertTrue(runCatching { repo.getCapabilities() }.isFailure)
        assertTrue(runCatching { repo.listSessions() }.isFailure)
        assertEquals(4, calls.size)
        assertNotEquals("GET", calls.first().method)
    }

    @Test fun cancellationStopsRetry() = runBlocking {
        val job = launch { repo.listProjects() }
        withTimeout(3000) { started.await() }
        job.cancelAndJoin()
        assertEquals(1, calls.size)
    }

    @Test fun changedBootOrCredentialsPreventReplay() = runBlocking {
        repo.recordTargetOnline(target, TukaCapabilitiesResponse(bootId = "one"))
        val result = async { runCatching { repo.listProjects() } }
        withTimeout(3000) { started.await() }
        repo.recordTargetOnline(target, TukaCapabilitiesResponse(bootId = "two"))
        assertTrue(result.await().isFailure)
        assertEquals(1, calls.size)
        targets.value = TukaTargetState(listOf(target.copy(token = "y".repeat(40))))
        assertTrue(runCatching { repo.listProjects(target) }.isFailure)
        assertEquals(2, calls.size)
    }
}
