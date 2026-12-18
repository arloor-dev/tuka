package com.anonymous.stocknative.nativeapp.core.agent

import kotlinx.serialization.json.Json
import okhttp3.HttpUrl.Companion.toHttpUrl
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class TukaTargetAndMediaTest {
    private val json = Json { ignoreUnknownKeys = true }
    private val token64 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    private val target = TukaTarget(
        id = "desktop-custom",
        name = "桌面 Tuka",
        baseUrl = "https://tuke.arloor.com/tuka",
        token = token64,
    )

    private val customTarget = TukaTarget(
        id = "desktop-custom",
        name = "桌面 Tuka",
        baseUrl = "https://tuka.arloor.com",
        token = token64,
    )

    @Test
    fun `empty selection cannot connect and retired selection falls back to a custom target`() {
        val empty = TukaTargetState()
        assertEquals("", empty.activeTargetId)
        assertEquals(unconfiguredTukaTarget(), empty.activeTarget)
        assertFalse(empty.activeTarget.isConfigured)
        assertNull(empty.activeTarget.resolveBearerToken())

        val saved = json.decodeFromString<List<TukaTarget>>(
            """[{"id":"desktop-custom","name":"桌面 Tuka","baseUrl":"https://tuka.arloor.com","token":"$token64","isBuiltIn":false}]""",
        )
        val restored = TukaTargetState(targets = saved, activeTargetId = "default-cloud-tuka")
        assertEquals(customTarget, restored.activeTarget)
        assertEquals(token64, restored.activeTarget.resolveBearerToken())
    }

    @Test
    fun `custom target requires static token`() {
        assertTrue(customTarget.isConfigured)
        assertEquals(token64, customTarget.resolveBearerToken())
        assertNull(customTarget.copy(token = "short").resolveBearerToken())
        assertFalse(customTarget.copy(token = "short").isConfigured)

        assertTrue(
            AgentImageProxy.matchesTukaApiUrl(
                "https://tuka.arloor.com/api/chat/media/abc".toHttpUrl(),
                customTarget,
            ),
        )
        assertFalse(
            AgentImageProxy.matchesTukaApiUrl(
                "https://tuka.arloor.com/api/mobile/me".toHttpUrl(),
                customTarget,
            ),
        )
    }

    @Test
    fun `normalizeTukaBaseUrl preserves path prefix and removes trailing slash`() {
        assertEquals("https://tuke.arloor.com/tuka", normalizeTukaBaseUrl(" https://tuke.arloor.com/tuka/ "))
        assertEquals("http://192.168.1.10:18789", normalizeTukaBaseUrl("http://192.168.1.10:18789/"))
        assertEquals("", normalizeTukaBaseUrl("ftp://example.com"))
        assertEquals("", normalizeTukaBaseUrl("not-a-url"))
    }

    @Test
    fun `parseTukaConnectUri parses valid pairing uri and rejects short token`() {
        val uri = "tuka://connect?v=1&url=https%3A%2F%2Ftuka.arloor.com&token=$token64&name=WorkPC"
        val parsed = parseTukaConnectUri(uri)
        assertNotNull(parsed)
        assertEquals("1", parsed!!.version)
        assertEquals("https://tuka.arloor.com", parsed.baseUrl)
        assertEquals(token64, parsed.token)
        assertEquals("WorkPC", parsed.name)

        assertNull(parseTukaConnectUri("tuka://connect?v=1&url=https%3A%2F%2Ftuka.arloor.com&token=short"))
    }

    @Test
    fun `parseTukaConnectUri v2 and displayTukaTargetEndpoint format relay summary safely`() {
        val pin = "a".repeat(64)
        val pair = "b".repeat(64)
        val relayUrl = "https://relay.arloor.com/i/$pin"
        val v2Uri = "tuka://connect?v=2&url=https%3A%2F%2Frelay.arloor.com%2Fi%2F$pin&pair=$pair&name=MacMini"
        val parsed = parseTukaConnectUri(v2Uri)
        assertNotNull(parsed)
        assertEquals("2", parsed!!.version)
        assertEquals(relayUrl, parsed.baseUrl)
        assertEquals("MacMini", parsed.name)
        assertTrue(parsed.token.startsWith("t2.$pin.$pair."))

        val info = parseRelayEndpointInfo(relayUrl)
        assertEquals(RelayEndpointInfo(host = "relay.arloor.com", fingerprint = pin), info)

        val relayTarget = TukaTarget(
            id = "relay-1",
            name = "MacMini",
            baseUrl = relayUrl,
            token = parsed.token,
        )
        assertTrue(relayTarget.isRelayV2)
        assertEquals("relay.arloor.com · 指纹 aaaaaaaa…aaaa", displayTukaTargetEndpoint(relayTarget))
        assertEquals("端到端加密 · 公网中继", displayTukaTargetConnectionSummary(relayTarget))
        assertEquals("自定义直连", displayTukaTargetConnectionSummary(customTarget))
        assertEquals("尚未配置", displayTukaTargetConnectionSummary(unconfiguredTukaTarget()))
    }

    @Test
    fun `resolve handles tuka media uri, relative path, external image proxy, and workspace file`() {
        val mediaId = "a".repeat(64)
        val fromUri = AgentImageProxy.resolve("tuka-media://$mediaId", target, thumbnailWidth = 640)
        assertNotNull(fromUri)
        assertEquals("https://tuke.arloor.com/tuka/api/chat/media/$mediaId?w=640", fromUri!!.coilData)
        assertEquals("https://tuke.arloor.com/tuka/api/chat/media/$mediaId", fromUri.originalUrl)

        val fromPath = AgentImageProxy.resolve("/api/chat/media/$mediaId", target)
        assertNotNull(fromPath)
        assertEquals("https://tuke.arloor.com/tuka/api/chat/media/$mediaId", fromPath!!.coilData)

        val external = AgentImageProxy.resolve("https://example.com/chart.png", target)
        assertNotNull(external)
        assertEquals(ResolvedAgentAssetKind.EXTERNAL_PROXY, external!!.kind)
        assertEquals(
            "https://tuke.arloor.com/tuka/api/chat/image_proxy?url=https%3A%2F%2Fexample.com%2Fchart.png",
            external.coilData,
        )

        val workspace = AgentImageProxy.resolve("output/plot.png", target, sessionId = "sess-1", thumbnailWidth = 800)
        assertNotNull(workspace)
        assertEquals(ResolvedAgentAssetKind.WORKSPACE_FILE, workspace!!.kind)
        assertTrue((workspace.coilData as String).contains("/api/chat/workspace/file?sessionId=sess-1&path=output%2Fplot.png&w=800"))

        val spaced = "/Users/bytedance/Library/Application Support/tuka/browser-runs/ea4b8b22833cbfc5fe3670c81c9a5101/d2e60cbf-2eb4-4481-8823-1ffc11c31b0e/screenshots/shot-14.png"
        val fromRaw = AgentImageProxy.resolve(spaced, target)
        val fromEncoded = AgentImageProxy.resolve(spaced.replace(" ", "%20"), target)
        assertNotNull(fromRaw)
        assertEquals(fromRaw!!.coilData, fromEncoded!!.coilData)
        val coil = fromRaw.coilData as String
        assertTrue(coil.contains("Application%20Support"))
        assertFalse(coil.contains("%2520"))
    }

    @Test
    fun `external originals and thumbnails use canonical width-specific keys`() {
        val raw = "https://example.com/chart.png?a=1&b=2"
        val original = AgentImageProxy.resolve(raw, target)!!
        val thumbnail = AgentImageProxy.resolve(raw, target, thumbnailWidth = 960)!!
        assertEquals("${target.id}:proxy:$raw:w0", original.cacheKey)
        assertEquals("${target.id}:proxy:$raw:w960", thumbnail.cacheKey)
        assertEquals("${original.originalUrl}&w=960", thumbnail.coilData)
        assertEquals(original.originalUrl, thumbnail.originalUrl)
        assertEquals(original, AgentImageProxy.resolve(thumbnail.coilData as String, target))
        assertEquals(thumbnail, AgentImageProxy.resolve(original.originalUrl, target, thumbnailWidth = 960))
    }

    @Test
    fun `small image reuse requires both positive dimensions to fit the bucket`() {
        assertTrue(AgentImageProxy.isWithinThumbnailBucket(ImageDimension(1024, 1)))
        assertTrue(AgentImageProxy.isWithinThumbnailBucket(ImageDimension(1, 1024)))
        assertFalse(AgentImageProxy.isWithinThumbnailBucket(ImageDimension(1025, 1)))
        assertFalse(AgentImageProxy.isWithinThumbnailBucket(ImageDimension(1, 1025)))
        assertFalse(AgentImageProxy.isWithinThumbnailBucket(ImageDimension(0, 1024)))
        assertFalse(AgentImageProxy.isWithinThumbnailBucket(null))
        assertEquals(960, AgentImageProxy.lightboxThumbnailWidth(ImageDimension(800, 600)))
        assertNull(AgentImageProxy.lightboxThumbnailWidth(ImageDimension(1600, 900)))
        assertNull(AgentImageProxy.lightboxThumbnailWidth(null))
    }

    @Test
    fun `lightboxNeighborIndices returns next then prev within gallery bounds`() {
        assertEquals(emptyList<Int>(), AgentImageProxy.lightboxNeighborIndices(0, 0))
        assertEquals(emptyList<Int>(), AgentImageProxy.lightboxNeighborIndices(0, 1))
        assertEquals(listOf(1), AgentImageProxy.lightboxNeighborIndices(0, 3))
        assertEquals(listOf(2, 0), AgentImageProxy.lightboxNeighborIndices(1, 3))
        assertEquals(listOf(1), AgentImageProxy.lightboxNeighborIndices(2, 3))
        assertEquals(emptyList<Int>(), AgentImageProxy.lightboxNeighborIndices(-1, 3))
        assertEquals(emptyList<Int>(), AgentImageProxy.lightboxNeighborIndices(3, 3))
    }

    @Test
    fun `session detail accepts optional original image dimensions`() {
        val detail = json.decodeFromString<SessionDetailResponse>(
            """{"imageDimensions":{"https://example.com/chart.png":{"width":1200,"height":630}}}""",
        )
        assertEquals(mapOf("https://example.com/chart.png" to ImageDimension(1200, 630)), detail.imageDimensions)
        assertTrue(json.decodeFromString<SessionDetailResponse>("{}").imageDimensions.isEmpty())
    }

    @Test
    fun `matchesTukaApiUrl scopes bearer auth strictly to target prefix`() {
        assertTrue(
            AgentImageProxy.matchesTukaApiUrl(
                "https://tuke.arloor.com/tuka/api/chat/media/abc".toHttpUrl(),
                target,
            ),
        )
        assertFalse(
            AgentImageProxy.matchesTukaApiUrl(
                "https://tuke.arloor.com/mobile-api/api/mobile/me".toHttpUrl(),
                target,
            ),
        )
        assertFalse(
            AgentImageProxy.matchesTukaApiUrl(
                "https://evil.example.com/tuka/api/chat/media/abc".toHttpUrl(),
                target,
            ),
        )
    }

    @Test
    fun `decodes tuka media upload response and ask_user pending question`() {
        val upload = json.decodeFromString<TukaUploadMediaResponse>(
            """
            {
              "media": {
                "id": "${"b".repeat(64)}",
                "uri": "tuka-media://${"b".repeat(64)}",
                "url": "/api/chat/media/${"b".repeat(64)}",
                "mimeType": "image/png",
                "size": 1234,
                "name": "test.png"
              }
            }
            """.trimIndent(),
        )
        assertEquals("tuka-media://${"b".repeat(64)}", upload.media.uri)
        assertEquals("/api/chat/media/${"b".repeat(64)}", upload.media.url)

        val runEvents = json.decodeFromString<RunEventsResponse>(
            """
            {
              "events": [],
              "nextCursor": 3,
              "running": true,
              "pendingQuestion": {
                "requestId": "req-1",
                "sessionId": "sess-1",
                "questions": [{
                  "id": "q1",
                  "header": "风格",
                  "question": "你希望输出什么格式？",
                  "multiSelect": false,
                  "options": [
                    {"label": "表格", "description": "适合横向对比"},
                    {"label": "要点列表"}
                  ]
                }]
              }
            }
            """.trimIndent(),
        )
        assertNotNull(runEvents.pendingQuestion)
        assertEquals("req-1", runEvents.pendingQuestion!!.requestId)
        assertEquals("q1", runEvents.pendingQuestion!!.questions[0].id)
        assertEquals(2, runEvents.pendingQuestion!!.questions[0].options.size)
    }

    @Test
    fun `direct target base paths preserve prefix and isolate same-domain media auth`() {
        val home = customTarget.copy(
            id = "direct-home-pc",
            baseUrl = normalizeTukaBaseUrl(" https://proxy.example.com/workspaces/home-pc/ "),
            token = "a".repeat(64),
        )
        val laptop = customTarget.copy(
            id = "direct-laptop",
            baseUrl = normalizeTukaBaseUrl("https://proxy.example.com/workspaces/laptop"),
            token = "b".repeat(64),
        )
        val root = customTarget.copy(
            id = "direct-root",
            baseUrl = normalizeTukaBaseUrl("https://proxy.example.com"),
            token = "c".repeat(64),
        )
        assertEquals("https://proxy.example.com/workspaces/home-pc", home.baseUrl)
        assertEquals("https://proxy.example.com/workspaces/laptop", laptop.baseUrl)

        val homeMedia = "https://proxy.example.com/workspaces/home-pc/api/chat/media/abc".toHttpUrl()
        val laptopMedia = "https://proxy.example.com/workspaces/laptop/api/chat/media/abc".toHttpUrl()
        val rootMedia = "https://proxy.example.com/api/chat/media/abc".toHttpUrl()
        val nearby = "https://proxy.example.com/workspaces/home-pc2/api/chat/media/abc".toHttpUrl()

        assertTrue(AgentImageProxy.matchesTukaApiUrl(homeMedia, home))
        assertFalse(AgentImageProxy.matchesTukaApiUrl(homeMedia, laptop))
        assertFalse(AgentImageProxy.matchesTukaApiUrl(homeMedia, root))
        assertTrue(AgentImageProxy.matchesTukaApiUrl(laptopMedia, laptop))
        assertFalse(AgentImageProxy.matchesTukaApiUrl(laptopMedia, home))
        assertTrue(AgentImageProxy.matchesTukaApiUrl(rootMedia, root))
        assertFalse(AgentImageProxy.matchesTukaApiUrl(rootMedia, home))
        assertFalse(AgentImageProxy.matchesTukaApiUrl(nearby, home))

        val resolved = AgentImageProxy.resolve("/api/chat/media/abc", home, thumbnailWidth = 640)
        assertNotNull(resolved)
        assertEquals(
            "https://proxy.example.com/workspaces/home-pc/api/chat/media/abc?w=640",
            resolved!!.coilData,
        )

        val uri = "tuka://connect?v=1&url=https%3A%2F%2Fproxy.example.com%2Fworkspaces%2Fhome-pc&token=$token64"
        val parsed = parseTukaConnectUri(uri)
        assertNotNull(parsed)
        assertEquals("https://proxy.example.com/workspaces/home-pc", parsed!!.baseUrl)
    }

}
