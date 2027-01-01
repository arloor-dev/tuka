package com.arloor.tuka.core.agent

import android.util.Base64
import androidx.test.platform.app.InstrumentationRegistry
import java.io.IOException
import java.security.KeyStore
import java.security.cert.CertificateException
import java.security.cert.CertificateFactory
import javax.net.ssl.SSLContext
import javax.net.ssl.TrustManagerFactory
import javax.net.ssl.X509TrustManager
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.OkHttpClient
import okhttp3.Protocol
import okhttp3.Request
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assert.assertThrows
import org.junit.Assume.assumeTrue
import org.junit.Test

/** Isolated emulator + adb reverse. Only the outer client trusts the temporary test CA. */
class RelayV3Test {
    @Test fun handshake() {
        val args = InstrumentationRegistry.getArguments()
        assumeTrue(args.containsKey("relayPort"))
        val port = requireNotNull(args.getString("relayPort")).toInt()
        val pin = requireNotNull(args.getString("relayPin"))
        val ca = Base64.decode(requireNotNull(args.getString("relayCA")), Base64.DEFAULT)
        val store = KeyStore.getInstance(KeyStore.getDefaultType()).apply {
            load(null, null)
            setCertificateEntry("fixture", CertificateFactory.getInstance("X.509").generateCertificate(ca.inputStream()))
        }
        val trust = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm()).run {
            init(store)
            trustManagers.filterIsInstance<X509TrustManager>().single()
        }
        val ssl = SSLContext.getInstance("TLS").apply { init(null, arrayOf(trust), null) }
        val transport = OkHttpClient.Builder().sslSocketFactory(ssl.socketFactory, trust).build()
        val relay = "https://127.0.0.1:$port/i/$pin/e2e".toHttpUrl()
        val request = Request.Builder().url("https://tuka.invalid/healthz").build()
        pinnedClient(relay, pin, transport).newCall(request).execute().use {
            assertEquals(200, it.code)
            assertEquals(Protocol.HTTP_2, it.protocol)
            assertEquals("TLS_AES_256_GCM_SHA384", it.handshake!!.cipherSuite.javaName)
        }
        val rejected = assertThrows(IOException::class.java) {
            pinnedClient(relay, "0".repeat(64), transport).newCall(request).execute().close()
        }
        assertTrue(generateSequence<Throwable>(rejected) { it.cause }.any { it is CertificateException })
        assertFalse(rejected.isTransientReadFailure())
    }
}
