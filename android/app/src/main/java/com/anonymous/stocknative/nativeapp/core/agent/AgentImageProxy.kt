package com.anonymous.stocknative.nativeapp.core.agent

import android.content.Context
import android.content.Intent
import android.graphics.drawable.BitmapDrawable
import android.graphics.drawable.Drawable
import android.util.Base64
import androidx.core.content.FileProvider
import coil.imageLoader
import coil.memory.MemoryCache
import coil.request.ImageRequest
import coil.size.Size
import com.anonymous.stocknative.nativeapp.core.data.SessionStore
import java.io.File
import java.net.URLEncoder
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.Job
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import okhttp3.HttpUrl
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.Interceptor
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response

enum class ResolvedAgentAssetKind {
    MEDIA,
    EXTERNAL_PROXY,
    WORKSPACE_FILE,
    INLINE_DATA,
}

data class ResolvedAgentAsset(
    val kind: ResolvedAgentAssetKind,
    /** Coil 请求数据：HTTP URL 字符串或解码后的图片字节数组（Inline data URI）。 */
    val coilData: Any,
    /** 原图/下载 HTTP URL（用于全屏大图查看或文件下载）；Inline data URI 为原始字符串。 */
    val originalUrl: String,
    /** 与 targetId 绑定的 Coil 内存/磁盘缓存键，避免切换 Tuka 目标时串缓存。 */
    val cacheKey: String,
)

/**
 * 将 Tuka 返回或 Markdown 引用的各类图片/文件地址统一解析到当前 Tuka 目标的认证端点：
 * - `tuka-media://<sha256>` / `/api/chat/media/<sha256>` → `<baseUrl>/api/chat/media/<sha256>[?w=...]`
 * - 外链 `http(s)://...` → `<baseUrl>/api/chat/image_proxy?url=...`
 * - 工作区文件路径 / `file://...` → `<baseUrl>/api/chat/workspace/file?sessionId=...&path=...`
 * - `data:image/...;base64,...` → 解码为 ByteArray 供 Coil 直接渲染
 */
object AgentImageProxy {
    private const val MAX_SOURCE_URL_LENGTH = 4096
    private val dataImageRegex = Regex("^data:image/(png|jpeg|jpg|webp|gif);base64,", RegexOption.IGNORE_CASE)
    private val schemeRegex = Regex("^[a-zA-Z][a-zA-Z0-9+.-]*:")
    private val windowsDriveRegex = Regex("^[a-zA-Z]:[\\\\/]")

    private val originalPrewarms = ConcurrentHashMap<String, Job>()
    private val thumbnailFallbackWidths = intArrayOf(960, 720, 640, 320)

    fun isWithinThumbnailBucket(dim: ImageDimension?, bucket: Int = 1024): Boolean =
        dim != null && dim.width > 0 && dim.height > 0 && maxOf(dim.width, dim.height) <= bucket

    fun lightboxThumbnailWidth(dim: ImageDimension?): Int? =
        if (isWithinThumbnailBucket(dim)) 960 else null

    /**
     * Returns adjacent neighbor indices `[next, prev]` in lightbox prefetch order
     * (forward navigation first, matching desktop's `prefetch_neighbors`).
     */
    fun lightboxNeighborIndices(currentIndex: Int, total: Int): List<Int> {
        if (total <= 1 || currentIndex !in 0 until total) return emptyList()
        return buildList(2) {
            if (currentIndex + 1 < total) add(currentIndex + 1)
            if (currentIndex > 0) add(currentIndex - 1)
        }
    }

    fun buildLightboxImageRequest(
        context: Context,
        asset: ResolvedAgentAsset,
        thumbnailWidth: Int?,
    ): ImageRequest = ImageRequest.Builder(context)
        .data(asset.coilData)
        .memoryCacheKey(asset.cacheKey)
        .diskCacheKey(asset.cacheKey)
        .apply {
            if (thumbnailWidth != null || asset.kind == ResolvedAgentAssetKind.EXTERNAL_PROXY) {
                size(Size.ORIGINAL)
            }
        }
        .crossfade(false)
        .build()

    fun peekMemoryCachedDrawable(context: Context, cacheKey: String): Drawable? {
        val bitmap = context.imageLoader.memoryCache
            ?.get(MemoryCache.Key(cacheKey))
            ?.bitmap
            ?.takeIf { !it.isRecycled }
            ?: return null
        return BitmapDrawable(context.resources, bitmap)
    }

    fun findCachedThumbnailDrawable(
        context: Context,
        rawSource: String,
        target: TukaTarget,
        sessionId: String?,
    ): Drawable? {
        for (width in thumbnailFallbackWidths) {
            val resolved = resolve(rawSource, target, sessionId, thumbnailWidth = width) ?: continue
            val cached = peekMemoryCachedDrawable(context, resolved.cacheKey)
            if (cached != null) return cached
        }
        return null
    }

    fun prewarmOriginal(context: Context, rawSource: String, target: TukaTarget, sessionId: String?) {
        val asset = resolve(rawSource, target, sessionId) ?: return
        if (asset.kind != ResolvedAgentAssetKind.EXTERNAL_PROXY) return
        enqueueLightboxPrewarm(context, asset, thumbnailWidth = null)
    }

    fun prewarmLightboxImage(
        context: Context,
        rawSource: String,
        target: TukaTarget,
        sessionId: String?,
        dim: ImageDimension? = null,
    ) {
        val thumbnailWidth = lightboxThumbnailWidth(dim)
        val asset = resolve(rawSource, target, sessionId, thumbnailWidth = thumbnailWidth) ?: return
        if (asset.kind == ResolvedAgentAssetKind.INLINE_DATA) return
        enqueueLightboxPrewarm(context, asset, thumbnailWidth = thumbnailWidth)
    }

    private fun enqueueLightboxPrewarm(
        context: Context,
        asset: ResolvedAgentAsset,
        thumbnailWidth: Int?,
    ) {
        val appContext = context.applicationContext
        if (peekMemoryCachedDrawable(appContext, asset.cacheKey) != null) return
        val job = originalPrewarms.computeIfAbsent(asset.cacheKey) {
            val request = buildLightboxImageRequest(appContext, asset, thumbnailWidth)
            appContext.imageLoader.enqueue(request).job
        }
        job.invokeOnCompletion { originalPrewarms.remove(asset.cacheKey, job) }
    }

    fun originalPrewarm(cacheKey: String): Job? = originalPrewarms[cacheKey]

    fun resolve(
        rawSource: String,
        target: TukaTarget,
        sessionId: String? = null,
        thumbnailWidth: Int? = null,
    ): ResolvedAgentAsset? {
        val trimmed = rawSource.trim()
        if (trimmed.isEmpty()) return null

        val match = dataImageRegex.find(trimmed)
        if (match != null) {
            val base64Payload = trimmed.substring(match.range.last + 1)
            val bytes = runCatching { Base64.decode(base64Payload, Base64.DEFAULT) }.getOrNull()
                ?.takeIf { it.isNotEmpty() }
                ?: return null
            return ResolvedAgentAsset(
                kind = ResolvedAgentAssetKind.INLINE_DATA,
                coilData = bytes,
                originalUrl = trimmed,
                cacheKey = "inline:${trimmed.length}:${trimmed.take(64).hashCode()}",
            )
        }

        val base = normalizeTukaBaseUrl(target.baseUrl)
        if (base.isEmpty()) return null

        if (trimmed.startsWith("tuka-media://")) {
            val id = trimmed.removePrefix("tuka-media://").trim('/')
            if (id.isEmpty()) return null
            val orig = "$base/api/chat/media/${encodePathSegment(id)}"
            val url = if (thumbnailWidth != null && thumbnailWidth > 0) "$orig?w=$thumbnailWidth" else orig
            return ResolvedAgentAsset(
                kind = ResolvedAgentAssetKind.MEDIA,
                coilData = url,
                originalUrl = orig,
                cacheKey = "${target.id}:media:$id:w${thumbnailWidth ?: 0}",
            )
        }

        if (trimmed.startsWith("/api/chat/media/")) {
            val cleanPath = trimmed.substringBefore('?')
            val id = cleanPath.removePrefix("/api/chat/media/").trim('/')
            if (id.isEmpty()) return null
            val orig = "$base$cleanPath"
            val url = if (thumbnailWidth != null && thumbnailWidth > 0) "$orig?w=$thumbnailWidth" else orig
            return ResolvedAgentAsset(
                kind = ResolvedAgentAssetKind.MEDIA,
                coilData = url,
                originalUrl = orig,
                cacheKey = "${target.id}:media:$id:w${thumbnailWidth ?: 0}",
            )
        }

        if (trimmed.startsWith("$base/api/chat/")) {
            if (trimmed.substringBefore('?') == "$base/api/chat/image_proxy") {
                val source = trimmed.toHttpUrlOrNull()?.queryParameter("url") ?: return null
                return resolveExternalImage(source, base, target, thumbnailWidth)
            }
            return ResolvedAgentAsset(
                kind = ResolvedAgentAssetKind.MEDIA,
                coilData = trimmed,
                originalUrl = trimmed,
                cacheKey = "${target.id}:direct:$trimmed",
            )
        }

        if (trimmed.startsWith("http://", ignoreCase = true) || trimmed.startsWith("https://", ignoreCase = true)) {
            return resolveExternalImage(trimmed, base, target, thumbnailWidth)
        }

        if (schemeRegex.containsMatchIn(trimmed) &&
            !trimmed.startsWith("file:", ignoreCase = true) &&
            !windowsDriveRegex.containsMatchIn(trimmed)
        ) {
            return null
        }

        val sessionQuery = sessionId?.takeIf { it.isNotBlank() }?.let { "sessionId=${encodeQuery(it)}&" }.orEmpty()
        val localPath = decodeLocalImagePath(trimmed)
        val orig = "$base/api/chat/workspace/file?${sessionQuery}path=${encodeQuery(localPath)}"
        val url = if (thumbnailWidth != null && thumbnailWidth > 0) "$orig&w=$thumbnailWidth" else orig
        return ResolvedAgentAsset(
            kind = ResolvedAgentAssetKind.WORKSPACE_FILE,
            coilData = url,
            originalUrl = orig,
            cacheKey = "${target.id}:ws:${sessionId.orEmpty()}:$trimmed:w${thumbnailWidth ?: 0}",
        )
    }

    private fun resolveExternalImage(
        source: String,
        base: String,
        target: TukaTarget,
        thumbnailWidth: Int?,
    ): ResolvedAgentAsset? {
        if (source.length > MAX_SOURCE_URL_LENGTH) return null
        val parsed = source.toHttpUrlOrNull() ?: return null
        val width = thumbnailWidth?.takeIf { it > 0 } ?: 0
        val original = "$base/api/chat/image_proxy?url=${encodeQuery(parsed.toString())}"
        val url = if (width > 0) "$original&w=$width" else original
        return ResolvedAgentAsset(
            kind = ResolvedAgentAssetKind.EXTERNAL_PROXY,
            coilData = url,
            originalUrl = original,
            cacheKey = "${target.id}:proxy:$parsed:w$width",
        )
    }

    internal fun matchesTukaApiUrl(url: HttpUrl, target: TukaTarget): Boolean {
        val base = normalizeTukaBaseUrl(target.baseUrl).toHttpUrlOrNull() ?: return false
        if (url.scheme != base.scheme || url.host != base.host || url.port != base.port) return false
        val basePrefix = base.encodedPath.trimEnd('/')
        val expectedPrefix = "$basePrefix/api/chat/"
        return url.encodedPath.startsWith(expectedPrefix)
    }

    private fun encodeQuery(value: String): String =
        URLEncoder.encode(value, "UTF-8").replace("+", "%20")

    /** Decode `%HH` once so an already-encoded local path is not sent as `%2520`. */
    private fun decodeLocalImagePath(raw: String): String {
        val stripped = if (raw.startsWith("file://", ignoreCase = true)) {
            var rest = raw.substring(7)
            if (rest.length >= 3 && rest[0] == '/' && rest[1].isLetter() && rest[2] == ':') {
                rest = rest.substring(1)
            }
            rest
        } else {
            raw
        }
        if (!stripped.contains('%')) return stripped
        val out = StringBuilder(stripped.length)
        val pending = ArrayList<Byte>(stripped.length)
        fun flush() {
            if (pending.isEmpty()) return
            out.append(String(pending.toByteArray(), Charsets.UTF_8))
            pending.clear()
        }
        var i = 0
        while (i < stripped.length) {
            if (stripped[i] == '%' && i + 2 < stripped.length) {
                val hi = stripped[i + 1].digitToIntOrNull(16)
                val lo = stripped[i + 2].digitToIntOrNull(16)
                if (hi != null && lo != null) {
                    pending.add(((hi shl 4) or lo).toByte())
                    i += 3
                    continue
                }
            }
            flush()
            out.append(stripped[i])
            i++
        }
        flush()
        return out.toString()
    }

    private fun encodePathSegment(value: String): String =
        URLEncoder.encode(value, "UTF-8").replace("+", "%20")
}

/**
 * 为发往 Tuka 后端的 Coil 图片请求（/api/chat/media、/api/chat/image_proxy、/api/chat/workspace/file）
 * 动态注入对应 TukaTarget 的 Bearer Token（内置云端目标使用登录态 Token，自定义目标使用目标 Token）。
 */
class AgentImageAuthInterceptor(
    private val targetStore: TukaTargetStore,
    private val sessionStore: SessionStore,
) : Interceptor {
    private val imageClient = OkHttpClient()
    override fun intercept(chain: Interceptor.Chain): Response {
        val request = chain.request()
        val state = targetStore.state.value
        val sessionToken = sessionStore.getToken()
        val matched = listOf(state.activeTarget) + state.targets.filterNot { it.id == state.activeTarget.id }
        val bearer = matched.firstNotNullOfOrNull { candidate ->
            if (!AgentImageProxy.matchesTukaApiUrl(request.url, candidate)) return@firstNotNullOfOrNull null
            candidate.resolveBearerToken(sessionToken)
        }
        if (bearer.isNullOrBlank()) {
            return chain.proceed(request)
        }
        if (bearer.startsWith("t2.")) {
            val authenticated = request.newBuilder().header("Authorization", "Bearer $bearer").build()
            return imageClient.tukaCall(authenticated).execute()
        }
        return chain.proceed(
            request.newBuilder()
                .header("Authorization", "Bearer $bearer")
                .build(),
        )
    }
}

/**
 * 带 Bearer 认证下载 Tuka 附件并通过 FileProvider 拉起系统应用打开。
 */
class AgentAttachmentDownloader(
    private val context: Context,
    baseHttpClient: OkHttpClient,
    private val targetStore: TukaTargetStore,
    private val sessionStore: SessionStore,
) {
    private val downloadClient = baseHttpClient.newBuilder()
        .connectTimeout(15, TimeUnit.SECONDS)
        .readTimeout(60, TimeUnit.SECONDS)
        .build()

    suspend fun downloadAndOpen(
        rawUrl: String,
        displayName: String,
        mimeType: String,
        sessionId: String? = null,
    ): Result<Unit> = runCatching {
        val target = targetStore.currentTarget()
        val bearer = target.resolveBearerToken(sessionStore.getToken())
            ?: error(
                if (target.usesMobileSessionAuth) {
                    "请先登录账号后再下载云端附件"
                } else {
                    "Tuka 连接凭据无效"
                },
            )
        val resolved = AgentImageProxy.resolve(
            rawSource = rawUrl,
            target = target,
            sessionId = sessionId,
            thumbnailWidth = null,
        ) ?: error("附件地址无效")
        val targetUrl = resolved.originalUrl
        if (!targetUrl.startsWith("http://") && !targetUrl.startsWith("https://")) {
            error("不支持打开该附件地址")
        }

        val safeName = displayName.replace(Regex("[^A-Za-z0-9._\\-\\u4E00-\\u9FFF]"), "_")
            .ifBlank { "attachment.bin" }
        val targetFile = withContext(Dispatchers.IO) {
            val cacheDir = File(context.cacheDir, "agent_downloads/${target.id.take(12)}")
            cacheDir.mkdirs()
            val outFile = File(cacheDir, "${System.currentTimeMillis()}_$safeName")
            val req = Request.Builder()
                .url(targetUrl)
                .header("Authorization", "Bearer $bearer")
                .get()
                .build()
            downloadClient.tukaCall(req).execute().use { resp ->
                if (!resp.isSuccessful) {
                    error("下载附件失败（HTTP ${resp.code}）")
                }
                val body = resp.body ?: error("附件内容为空")
                outFile.outputStream().use { out -> body.byteStream().copyTo(out) }
            }
            outFile
        }

        val contentUri = FileProvider.getUriForFile(
            context,
            "${context.packageName}.fileprovider",
            targetFile,
        )
        val viewIntent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(contentUri, mimeType.ifBlank { "*/*" })
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        val chooser = Intent.createChooser(viewIntent, "打开附件：$displayName").apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        context.startActivity(chooser)
    }
}
