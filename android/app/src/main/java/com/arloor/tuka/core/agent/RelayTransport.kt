package com.arloor.tuka.core.agent

import java.io.IOException
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Proxy
import java.net.ServerSocket
import java.net.Socket
import java.net.SocketAddress
import java.security.MessageDigest
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import java.util.concurrent.TimeUnit
import javax.net.SocketFactory
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLPeerUnverifiedException
import javax.net.ssl.SSLSocketFactory
import javax.net.ssl.X509TrustManager
import kotlin.concurrent.thread
import okhttp3.Call
import okhttp3.ConnectionSpec
import okhttp3.HttpUrl
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.TlsVersion
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString
import okio.ByteString.Companion.toByteString
import org.bouncycastle.jce.provider.BouncyCastleProvider
import org.bouncycastle.jsse.BCSSLSocket
import org.bouncycastle.jsse.provider.BouncyCastleJsseProvider

// Keep cancellation, streaming response bodies and call timeouts on the inner
// OkHttp call. Only the outer client ever resolves the real relay hostname.
internal fun OkHttpClient.tukaCall(request: Request): Call {
    val auth = request.header("Authorization") ?: return newCall(request)
    if (auth.startsWith("Bearer t2.")) throw SSLPeerUnverifiedException("旧版中继已停用，请重新扫码配对 V3")
    if (!auth.startsWith("Bearer t3.")) return newCall(request)
    val pin = auth.removePrefix("Bearer t3.").substringBefore('.')
    val url = request.url
    val prefix = "/i/$pin"
    if (!url.isHttps || !pin.matches(Regex("[a-f0-9]{64}")) ||
        !url.encodedPath.startsWith("$prefix/") || url.username.isNotEmpty() || url.password.isNotEmpty()
    ) throw SSLPeerUnverifiedException("加密中继地址与设备公钥不匹配")
    val relay = url.newBuilder().encodedPath("$prefix/e2e").query(null).fragment(null).build()
    val inner = url.newBuilder().host("tuka.invalid").port(443)
        .encodedPath(url.encodedPath.removePrefix(prefix)).build()
    val client = synchronized(relayClients) {
        relayClients.getOrPut(relay) { pinnedClient(relay, pin) }
    }.newBuilder()
        .connectTimeout(connectTimeoutMillis.toLong(), TimeUnit.MILLISECONDS)
        .readTimeout(readTimeoutMillis.toLong(), TimeUnit.MILLISECONDS)
        .writeTimeout(writeTimeoutMillis.toLong(), TimeUnit.MILLISECONDS)
        .callTimeout(callTimeoutMillis.toLong(), TimeUnit.MILLISECONDS)
        .build()
    return client.newCall(request.newBuilder().url(inner).header("X-Tuka-Client", "Android").build())
}

private val relayClients = object : LinkedHashMap<HttpUrl, OkHttpClient>(16, 0.75f, true) {
    override fun removeEldestEntry(eldest: MutableMap.MutableEntry<HttpUrl, OkHttpClient>) = size > 16
}

internal fun pinnedClient(relay: HttpUrl, pin: String, transport: WebSocket.Factory = outer): OkHttpClient {
    val trust = object : X509TrustManager {
        override fun getAcceptedIssuers() = emptyArray<X509Certificate>()
        override fun checkClientTrusted(chain: Array<X509Certificate>, type: String) =
            throw CertificateException("No client certificates")
        override fun checkServerTrusted(chain: Array<X509Certificate>, type: String) {
            val leaf = chain.firstOrNull() ?: throw CertificateException("Missing certificate")
            val digest = MessageDigest.getInstance("SHA-256").digest(leaf.publicKey.encoded)
            if (digest.toByteString().hex() != pin) throw CertificateException("桌面端公钥不匹配")
        }
    }
    val ssl = SSLContext.getInstance("TLSv1.3", relayProvider)
    ssl.init(null, arrayOf(trust), null)
    if ("TLSv1.3" !in ssl.supportedSSLParameters.protocols) throw IOException("加密中继需要 TLS 1.3 支持")
    return OkHttpClient.Builder()
        .proxy(Proxy.NO_PROXY)
        .dns(object : okhttp3.Dns { override fun lookup(hostname: String) = listOf(InetAddress.getLoopbackAddress()) })
        .socketFactory(RelaySockets(relay, transport))
        .sslSocketFactory(RelayTls(ssl.socketFactory), trust)
        .connectionSpecs(listOf(ConnectionSpec.Builder(ConnectionSpec.MODERN_TLS)
            .tlsVersions(TlsVersion.TLS_1_3).cipherSuites("TLS_AES_256_GCM_SHA384").build()))
        .followRedirects(false)
        .retryOnConnectionFailure(false)
        .build()
}

// Do not replace Android's global TLS provider. Apply the PQ-only profile to
// every layered socket, before OkHttp configures ALPN and starts the handshake.
private val relayProvider by lazy { BouncyCastleJsseProvider(BouncyCastleProvider()) }

private class RelayTls(private val factory: SSLSocketFactory) : SSLSocketFactory() {
    override fun getDefaultCipherSuites() = arrayOf("TLS_AES_256_GCM_SHA384")
    override fun getSupportedCipherSuites() = defaultCipherSuites
    override fun createSocket(s: Socket, host: String, port: Int, close: Boolean): Socket {
        val socket = factory.createSocket(s, host, port, close)
        val bc = socket as BCSSLSocket
        bc.parameters = bc.parameters.apply {
            namedGroups = arrayOf("MLKEM768")
            signatureSchemes = arrayOf("mldsa65")
            signatureSchemesCert = arrayOf("mldsa65")
            protocols = arrayOf("TLSv1.3")
            cipherSuites = defaultCipherSuites
        }
        return socket
    }
    override fun createSocket(h: String, p: Int): Socket = throw IOException()
    override fun createSocket(h: InetAddress, p: Int): Socket = throw IOException()
    override fun createSocket(h: String, p: Int, a: InetAddress, l: Int): Socket = throw IOException()
    override fun createSocket(h: InetAddress, p: Int, a: InetAddress, l: Int): Socket = throw IOException()
}

private val outer = OkHttpClient.Builder().followRedirects(false)
    .connectionSpecs(listOf(ConnectionSpec.Builder(ConnectionSpec.MODERN_TLS).tlsVersions(TlsVersion.TLS_1_3).build()))
    .pingInterval(25, TimeUnit.SECONDS).build()

// Android's TLS provider requires a real connected socket. This transient
// loopback pair transports only TLS records. The listener closes before use.
private class RelaySockets(private val url: HttpUrl, private val transport: WebSocket.Factory) : SocketFactory() {
    override fun createSocket(): Socket = object : Socket() {
        override fun connect(endpoint: SocketAddress, timeout: Int) {
            val peer = ServerSocket(0, 1, InetAddress.getLoopbackAddress()).use { listener ->
                super.connect(InetSocketAddress(listener.inetAddress, listener.localPort), timeout)
                listener.soTimeout = 5000
                listener.accept().also {
                    if (it.port != localPort) {
                        it.close()
                        throw IOException("无效的本地连接")
                    }
                }
            }
            peer.tcpNoDelay = true
            transport.newWebSocket(Request.Builder().url(url).build(), object : WebSocketListener() {
                override fun onOpen(webSocket: WebSocket, response: Response) {
                    thread(name = "tuka-relay", isDaemon = true) {
                        try {
                            val buf = ByteArray(16384)
                            val input = peer.getInputStream()
                            while (true) {
                                val n = input.read(buf)
                                if (n < 0) break
                                while (webSocket.queueSize() > 1024 * 1024 && !peer.isClosed) Thread.sleep(10)
                                if (!webSocket.send(buf.toByteString(0, n))) break
                            }
                        } catch (_: IOException) {
                            // Inner call cancelled or TLS connection closed.
                        } finally {
                            webSocket.cancel()
                            peer.close()
                        }
                    }
                }
                override fun onMessage(webSocket: WebSocket, bytes: ByteString) {
                    try {
                        bytes.write(peer.getOutputStream())
                    } catch (_: IOException) {
                        webSocket.cancel()
                        peer.close()
                    }
                }
                override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                    peer.close()
                    webSocket.cancel()
                }
                override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
                    peer.close()
                }
            })
        }
    }
    override fun createSocket(h: String, p: Int): Socket = throw IOException()
    override fun createSocket(h: InetAddress, p: Int): Socket = throw IOException()
    override fun createSocket(h: String, p: Int, a: InetAddress, l: Int): Socket = throw IOException()
    override fun createSocket(h: InetAddress, p: Int, a: InetAddress, l: Int): Socket = throw IOException()
}
