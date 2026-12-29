package com.arloor.tuka.core.agent

import java.io.File
import java.io.IOException
import okhttp3.OkHttpClient
import okhttp3.Protocol
import okhttp3.Request
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test

class RelayTransportTest {
    @Test
    fun securePairing() {
        val pin = "c".repeat(64)
        val link = "tuka://connect?v=2&url=https://relay.example/i/$pin&pair=" + "a".repeat(64)
        val t = requireNotNull(parseTukaConnectUri(link))
        assertTrue(t.token.startsWith("t2.$pin."))
        assertNotEquals(t.token, parseTukaConnectUri(link)?.token)
        assertNull(parseTukaConnectUri("$link&token=bad"))
        assertNull(parseTukaConnectUri("$link&v=1"))
        assertNull(parseTukaConnectUri(link.replace("https:", "http:")))
        val request = Request.Builder().url("https://relay.example/api/chat/models")
            .header("Authorization", "Bearer ${t.token}").build()
        val mismatch = assertThrows(IOException::class.java) { OkHttpClient().tukaCall(request) }
        assertFalse(mismatch.isTransientReadFailure())
    }

    @Test
    fun liveRelay() {
        val path = System.getenv("TUKA_TEST_PAIR")
        assumeTrue(!path.isNullOrBlank())
        val link = File(path!!).readText()
        val client = OkHttpClient()
        val target = requireNotNull(parseTukaConnectUri(link))
        fun call(token: String, path: String) = client.tukaCall(
            Request.Builder().url("${target.baseUrl}/api/chat/$path")
                .header("Authorization", "Bearer $token").build(),
        ).execute()
        call(target.token, "capabilities").use {
            assertEquals(200, it.code)
            assertEquals(Protocol.HTTP_2, it.protocol)
        }
        call(target.token, "events").use { events ->
            assertTrue(events.body!!.source().readUtf8Line()!!.isNotBlank())
            call(target.token, "models").use { assertEquals(200, it.code) }
        }
        call(parseTukaConnectUri(link)!!.token, "capabilities").use { assertEquals(401, it.code) }
    }
}
