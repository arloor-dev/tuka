package com.arloor.tuka.core.agent

import java.io.File
import java.io.IOException
import java.security.KeyStore
import java.security.cert.CertificateFactory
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
        val link = "tuka://connect?v=3&url=https://relay.example/i/$pin&pair=" + "a".repeat(64)
        val t = requireNotNull(parseTukaConnectUri(link))
        assertTrue(t.token.startsWith("t3.$pin."))
        assertNotEquals(t.token, parseTukaConnectUri(link)?.token)
        assertNull(parseTukaConnectUri(link.replace("v=3", "v=2")))
        assertNull(parseTukaConnectUri("$link&token=bad"))
        assertNull(parseTukaConnectUri("$link&v=1"))
        assertNull(parseTukaConnectUri(link.replace("https:", "http:")))
        val request = Request.Builder().url("https://relay.example/api/chat/models")
            .header("Authorization", "Bearer ${t.token}").build()
        val mismatch = assertThrows(IOException::class.java) { OkHttpClient().tukaCall(request) }
        assertFalse(mismatch.isTransientReadFailure())
        val retired = request.newBuilder().header("Authorization", "Bearer t2.$pin.fixture").build()
        assertThrows(IOException::class.java) { OkHttpClient().tukaCall(retired) }
    }

    @Test
    fun liveRelay() {
        val path = System.getenv("TUKA_TEST_PAIR")
        assumeTrue(!path.isNullOrBlank())
        val link = File(path!!).readText()
        // The live fixture runs this method alone in a disposable Gradle test JVM.
        System.getenv("TUKA_TEST_RELAY_CA")?.let { ca ->
            val store = KeyStore.getInstance("JKS").apply {
                load(null, null)
                File(ca).inputStream().use {
                    setCertificateEntry("fixture", CertificateFactory.getInstance("X.509").generateCertificate(it))
                }
            }
            val file = File.createTempFile("relay-test", ".jks").also { it.deleteOnExit() }
            file.outputStream().use { store.store(it, charArrayOf()) }
            System.setProperty("javax.net.ssl.trustStore", file.absolutePath)
            System.setProperty("javax.net.ssl.trustStoreType", "JKS")
        }
        val client = OkHttpClient()
        val target = requireNotNull(parseTukaConnectUri(link))
        fun call(token: String, path: String) = client.tukaCall(
            Request.Builder().url("${target.baseUrl}/api/chat/$path")
                .header("Authorization", "Bearer $token").build(),
        ).execute()
        call(target.token, "capabilities").use {
            assertEquals(200, it.code)
            assertEquals(Protocol.HTTP_2, it.protocol)
            assertEquals("TLS_AES_256_GCM_SHA384", it.handshake!!.cipherSuite.javaName)
            assertEquals("TLSv1.3", it.handshake!!.tlsVersion.javaName)
        }
        call(target.token, "events").use { events ->
            assertTrue(events.body!!.source().readUtf8Line()!!.isNotBlank())
            call(target.token, "models").use { assertEquals(200, it.code) }
        }
        call(parseTukaConnectUri(link)!!.token, "capabilities").use { assertEquals(401, it.code) }
    }
}
