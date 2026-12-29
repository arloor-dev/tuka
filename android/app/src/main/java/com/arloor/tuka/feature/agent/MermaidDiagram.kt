package com.arloor.tuka.feature.agent

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color as AndroidColor
import android.util.LruCache
import android.view.MotionEvent
import android.view.ViewGroup
import android.webkit.JavascriptInterface
import android.webkit.WebResourceRequest
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.requiredHeight
import androidx.compose.foundation.layout.wrapContentHeight
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Fullscreen
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import com.arloor.tuka.ui.LoadingSpinner
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONObject
import kotlin.math.roundToInt
import kotlin.math.sqrt

internal data class MermaidKey(
    val source: String,
    val dark: Boolean,
    val widthPx: Int,
    val density: Float,
    val fontScale: Float,
)

internal sealed interface MermaidPreview {
    data class Image(val bitmap: Bitmap, val height: Dp, val clipped: Boolean) : MermaidPreview
    data object Invalid : MermaidPreview
}

// Per conversation. Never keep a WebView, Activity, or JS bridge in the cache.
internal class MermaidCache(val timeline: LazyListState?) : LruCache<MermaidKey, MermaidPreview>(16 * 1024 * 1024) {
    val renderLock = Mutex()

    override fun sizeOf(key: MermaidKey, value: MermaidPreview): Int =
        1024 + key.source.length * 2 + ((value as? MermaidPreview.Image)?.bitmap?.allocationByteCount ?: 0)
}

@Composable
internal fun NativeMermaidDiagram(
    source: String,
    cache: MermaidCache?,
    modifier: Modifier = Modifier,
) {
    val dark = MaterialTheme.colorScheme.surface.luminance() < 0.5f
    val density = LocalDensity.current
    BoxWithConstraints(modifier.fillMaxWidth()) {
        val request = MermaidKey(source, dark, constraints.maxWidth, density.density, density.fontScale)
        key(cache, request) {
            MermaidCard(request, cache)
        }
    }
}

@Composable
private fun MermaidCard(request: MermaidKey, cache: MermaidCache?) {
    var preview by remember { mutableStateOf(cache?.get(request)) }
    var rendering by remember { mutableStateOf(false) }
    var expanded by remember { mutableStateOf(false) }
    val shape = RoundedCornerShape(10.dp)
    val surface = MaterialTheme.colorScheme.surface
    val border = MaterialTheme.colorScheme.outline.copy(alpha = 0.55f)

    if (preview == null && request.widthPx > 0) {
        LaunchedEffect(Unit) {
            // Serialize cold renders. A recycled row cancels its wait; duplicate diagrams
            // recheck the cache once the first one has finished.
            val lock = cache?.renderLock ?: Mutex()
            lock.withLock {
                snapshotFlow { cache?.timeline?.isScrollInProgress == true }.first { !it }
                preview = cache?.get(request)
                if (preview == null) {
                    rendering = true
                    // A failed WebView load must not block the rest of the conversation.
                    withTimeoutOrNull(MERMAID_TIMEOUT_MS) { snapshotFlow { preview }.first { it != null } }
                    if (preview == null) preview = MermaidPreview.Invalid
                }
            }
        }
    }

    val result = preview
    if (result == MermaidPreview.Invalid) {
        MermaidRenderFallback(request.source, Modifier.fillMaxWidth())
        return
    }
    val image = result as? MermaidPreview.Image
    Box(
        Modifier.fillMaxWidth()
            .height(image?.height ?: MERMAID_INITIAL_HEIGHT)
            .clip(shape)
            .background(surface)
            .border(1.dp, border, shape)
            .testTag("agent.mermaid-diagram"),
    ) {
        if (image != null) {
            Image(
                bitmap = image.bitmap.asImageBitmap(),
                contentDescription = "Mermaid 图表",
                contentScale = ContentScale.FillBounds,
                modifier = Modifier.fillMaxSize().testTag("agent.mermaid-preview")
                    .clickable(onClickLabel = "放大查看") { expanded = true },
            )
            if (image.clipped) {
                Icon(
                    Icons.Default.Fullscreen, "查看完整图表",
                    Modifier.align(Alignment.BottomEnd).background(surface).padding(6.dp),
                )
            }
        } else if (rendering) {
            // Lay out once at the maximum viewport. Only the measured diagram is copied.
            MermaidBrowser(
                request,
                Modifier.fillMaxWidth().testTag("agent.mermaid-renderer")
                    .wrapContentHeight(Alignment.Top, unbounded = true)
                    .requiredHeight(MERMAID_MAX_HEIGHT),
                onPreview = {
                    cache?.put(request, it)
                    preview = it
                },
            )
            Box(Modifier.fillMaxSize().background(surface), contentAlignment = Alignment.Center) {
                LoadingSpinner(strokeWidth = 2.dp)
            }
        }
    }

    if (expanded) {
        // Use the original vector rendering for pinch zoom and for content beyond the preview.
        MermaidViewer(onDismiss = { expanded = false }) { onLoaded ->
            MermaidBrowser(
                request,
                Modifier.fillMaxSize().testTag("agent.mermaid-viewer"),
                onViewerLoaded = onLoaded,
            )
        }
    }
}

@Composable
internal fun MermaidViewer(
    onDismiss: () -> Unit,
    browser: @Composable (onLoaded: (Boolean) -> Unit) -> Unit,
) {
    Dialog(onDismissRequest = onDismiss, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        Box(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.surface)) {
            var loaded by remember { mutableStateOf<Boolean?>(null) }
            if (loaded == false) {
                Column(Modifier.align(Alignment.Center), horizontalAlignment = Alignment.CenterHorizontally) {
                    Text("图表加载失败")
                    TextButton(onClick = { loaded = null }) { Text("重试") }
                }
            } else {
                browser { if (loaded == null) loaded = it }
                if (loaded == null) {
                    LaunchedEffect(Unit) {
                        delay(MERMAID_TIMEOUT_MS)
                        if (loaded == null) loaded = false
                    }
                    LoadingSpinner(Modifier.align(Alignment.Center).testTag("agent.mermaid-viewer-loading"))
                }
            }
            IconButton(onClick = onDismiss, modifier = Modifier.align(Alignment.TopEnd)) {
                Icon(Icons.Default.Close, "关闭图表")
            }
        }
    }
}

@Composable
private fun MermaidRenderFallback(
    source: String,
    modifier: Modifier = Modifier,
) {
    Column(modifier = modifier) {
        Text(
            text = "流程图渲染失败，已显示 Mermaid 源码。",
            color = MaterialTheme.colorScheme.error,
            style = MaterialTheme.typography.labelSmall,
            modifier = Modifier.padding(bottom = 6.dp),
        )
        NativeMarkdownCodeBlock(
            codeBlock = MarkdownCodeBlock(source, "mermaid"),
            modifier = Modifier.fillMaxWidth(),
        )
    }
}

@Composable
private fun MermaidBrowser(
    request: MermaidKey,
    modifier: Modifier,
    onPreview: ((MermaidPreview) -> Unit)? = null,
    onViewerLoaded: ((Boolean) -> Unit)? = null,
) {
    AndroidView(
        modifier = modifier,
        factory = { context -> MermaidWebView(context, request, onPreview, onViewerLoaded) },
        onRelease = { it.release() },
    )
}

@SuppressLint("SetJavaScriptEnabled")
private class MermaidWebView(
    context: Context,
    private val request: MermaidKey,
    private var onPreview: ((MermaidPreview) -> Unit)?,
    private var onViewerLoaded: ((Boolean) -> Unit)?,
) : WebView(context) {
    init {
        setBackgroundColor(AndroidColor.TRANSPARENT)
        layoutParams = ViewGroup.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.MATCH_PARENT,
        )
        isVerticalScrollBarEnabled = onViewerLoaded != null
        isHorizontalScrollBarEnabled = onViewerLoaded != null
        overScrollMode = WebView.OVER_SCROLL_IF_CONTENT_SCROLLS
        // The bundled diagram viewer reads local assets on older WebView versions.
        @Suppress("DEPRECATION")
        settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = false
            allowContentAccess = false
            allowFileAccess = true
            allowFileAccessFromFileURLs = true
            allowUniversalAccessFromFileURLs = false
            blockNetworkLoads = true
            builtInZoomControls = true
            displayZoomControls = false
            setSupportZoom(true)
        }
        webViewClient = object : WebViewClient() {
            override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean =
                request.url.toString() != MERMAID_ASSET_URL
        }
        addJavascriptInterface(Bridge(), MERMAID_BRIDGE_NAME)
        loadUrl(MERMAID_ASSET_URL)
    }

    // Even during the initial paint the chat should own vertical drags.
    override fun onTouchEvent(event: MotionEvent): Boolean =
        onViewerLoaded != null && super.onTouchEvent(event)

    fun release() {
        onPreview = null
        onViewerLoaded = null
        removeJavascriptInterface(MERMAID_BRIDGE_NAME)
        stopLoading()
        destroy()
    }

    private inner class Bridge {
        @JavascriptInterface
        fun onReady() {
            post {
                if (isAttachedToWindow) {
                    evaluateJavascript("window.renderMermaid(${JSONObject.quote(request.source)}, ${request.dark});", null)
                }
            }
        }

        @JavascriptInterface
        fun onRendered(cssHeight: Int, wide: Boolean) {
            post {
                if (!isAttachedToWindow) return@post
                onViewerLoaded?.invoke(true)
                if (onPreview == null) return@post
                // JS completion precedes Chromium's paint. Wait for the matching visual state.
                postVisualStateCallback(0L, object : VisualStateCallback() {
                    override fun onComplete(requestId: Long) {
                        if (isAttachedToWindow && width > 0 && height > 0) {
                            onPreview?.invoke(snapshot(cssHeight, wide))
                        }
                    }
                })
            }
        }

        @JavascriptInterface
        fun onError() {
            post {
                onPreview?.invoke(MermaidPreview.Invalid)
                onViewerLoaded?.invoke(false)
            }
        }
    }

    private fun snapshot(cssHeight: Int, wide: Boolean): MermaidPreview.Image {
        val displayHeight = cssHeight.dp.coerceIn(MERMAID_MIN_HEIGHT, MERMAID_MAX_HEIGHT)
        val rows = (displayHeight.value * request.density).roundToInt().coerceIn(1, height)
        // Bound even a single high-DPI/tablet preview to ~8 MiB.
        val scale = sqrt(2_000_000f / width / rows).coerceAtMost(1f)
        val bitmap = Bitmap.createBitmap(
            (width * scale).roundToInt().coerceAtLeast(1),
            (rows * scale).roundToInt().coerceAtLeast(1),
            Bitmap.Config.ARGB_8888,
        )
        draw(Canvas(bitmap).apply { scale(scale, scale) })
        bitmap.prepareToDraw()
        return MermaidPreview.Image(bitmap, displayHeight, wide || cssHeight.dp > MERMAID_MAX_HEIGHT)
    }
}

private const val MERMAID_BRIDGE_NAME = "AndroidMermaid"
private const val MERMAID_TIMEOUT_MS = 15_000L
private const val MERMAID_ASSET_URL = "file:///android_asset/mermaid.html"
private val MERMAID_INITIAL_HEIGHT = 160.dp
private val MERMAID_MIN_HEIGHT = 96.dp
private val MERMAID_MAX_HEIGHT = 720.dp
