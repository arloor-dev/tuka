package com.anonymous.stocknative.nativeapp.feature.agent

import android.Manifest
import android.content.ContentUris
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.provider.MediaStore
import android.provider.Settings
import android.view.WindowManager
import android.widget.Toast
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.calculatePan
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.itemsIndexed
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.ArrowDropDown
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.outlined.Image
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChanged
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.DialogWindowProvider
import androidx.core.content.ContextCompat
import androidx.core.view.WindowCompat
import androidx.lifecycle.compose.LifecycleResumeEffect
import coil.compose.AsyncImage
import coil.request.ImageRequest
import com.anonymous.stocknative.nativeapp.ui.Primary
import com.anonymous.stocknative.nativeapp.ui.SpacingMd
import com.anonymous.stocknative.nativeapp.ui.SpacingSm
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

internal data class GalleryImage(
    val id: Long,
    val uri: Uri,
    val bucketId: String?,
    val bucketName: String?,
)

private data class GalleryAlbum(val id: String?, val name: String, val count: Int)

private enum class GalleryAccess { Full, Partial, Denied }

// 与 agentImageMimeType 支持的格式一致；HEIC 等格式上传会被拒绝，不在列表里展示。
private val GALLERY_MIME_TYPES = arrayOf("image/jpeg", "image/png", "image/webp", "image/gif")

private fun galleryPermissions(): Array<String> = when {
    Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE -> arrayOf(
        Manifest.permission.READ_MEDIA_IMAGES,
        Manifest.permission.READ_MEDIA_VISUAL_USER_SELECTED,
    )
    Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU -> arrayOf(Manifest.permission.READ_MEDIA_IMAGES)
    else -> arrayOf(Manifest.permission.READ_EXTERNAL_STORAGE)
}

private fun galleryAccess(context: Context): GalleryAccess {
    fun granted(permission: String) =
        ContextCompat.checkSelfPermission(context, permission) == PackageManager.PERMISSION_GRANTED
    return when {
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && granted(Manifest.permission.READ_MEDIA_IMAGES) ->
            GalleryAccess.Full
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE &&
            granted(Manifest.permission.READ_MEDIA_VISUAL_USER_SELECTED) -> GalleryAccess.Partial
        Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU && granted(Manifest.permission.READ_EXTERNAL_STORAGE) ->
            GalleryAccess.Full
        else -> GalleryAccess.Denied
    }
}

private suspend fun loadGalleryImages(context: Context): List<GalleryImage> = withContext(Dispatchers.IO) {
    val collection = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
        MediaStore.Images.Media.getContentUri(MediaStore.VOLUME_EXTERNAL)
    } else {
        MediaStore.Images.Media.EXTERNAL_CONTENT_URI
    }
    val projection = arrayOf(
        MediaStore.Images.Media._ID,
        MediaStore.Images.ImageColumns.BUCKET_ID,
        MediaStore.Images.ImageColumns.BUCKET_DISPLAY_NAME,
    )
    val selection = "${MediaStore.Images.Media.MIME_TYPE} IN (${GALLERY_MIME_TYPES.joinToString(",") { "?" }})"
    val sortOrder = "${MediaStore.Images.Media.DATE_ADDED} DESC, ${MediaStore.Images.Media._ID} DESC"
    runCatching {
        context.contentResolver.query(collection, projection, selection, GALLERY_MIME_TYPES, sortOrder)?.use { cursor ->
            val idIndex = cursor.getColumnIndexOrThrow(MediaStore.Images.Media._ID)
            val bucketIdIndex = cursor.getColumnIndex(MediaStore.Images.ImageColumns.BUCKET_ID)
            val bucketNameIndex = cursor.getColumnIndex(MediaStore.Images.ImageColumns.BUCKET_DISPLAY_NAME)
            buildList(cursor.count) {
                while (cursor.moveToNext()) {
                    val id = cursor.getLong(idIndex)
                    add(
                        GalleryImage(
                            id = id,
                            uri = ContentUris.withAppendedId(collection, id),
                            bucketId = if (bucketIdIndex >= 0) cursor.getString(bucketIdIndex) else null,
                            bucketName = if (bucketNameIndex >= 0) cursor.getString(bucketNameIndex) else null,
                        ),
                    )
                }
            }
        }
    }.getOrNull().orEmpty()
}

/**
 * 让 decorFitsSystemWindows = false 的全屏 Dialog 窗口真正铺满屏幕。
 * 否则窗口帧会被系统栏裁掉，而 Compose 仍按整屏高度布局，底部内容会落到屏幕外。
 */
@Composable
internal fun FullScreenDialogWindow(lightSystemBars: Boolean = false) {
    val window = (LocalView.current.parent as? DialogWindowProvider)?.window ?: return
    SideEffect {
        WindowCompat.getInsetsController(window, window.decorView).apply {
            isAppearanceLightStatusBars = lightSystemBars
            isAppearanceLightNavigationBars = lightSystemBars
        }
        window.setLayout(WindowManager.LayoutParams.MATCH_PARENT, WindowManager.LayoutParams.MATCH_PARENT)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            window.attributes = window.attributes.apply {
                fitInsetsTypes = 0
                fitInsetsSides = 0
                layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
            }
        } else {
            window.addFlags(WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                window.attributes = window.attributes.apply {
                    layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
                }
            }
        }
    }
}

/**
 * App 内相册选择器：网格多选，点击缩略图进入大图预览（左右滑动、双指/双击缩放），
 * 预览页可直接勾选。系统 Photo Picker 在部分 ROM 上无法预览未选中的图片，因此自建。
 * 未获得相册权限时可回退到系统选择器。
 */
@OptIn(ExperimentalComposeUiApi::class)
@Composable
internal fun AgentGalleryPicker(
    maxSelection: Int,
    onDismiss: () -> Unit,
    onConfirm: (List<Uri>) -> Unit,
    onUseSystemPicker: () -> Unit,
) {
    val context = LocalContext.current
    var access by remember { mutableStateOf(galleryAccess(context)) }
    var permissionRequested by remember { mutableStateOf(false) }
    var reloadKey by remember { mutableIntStateOf(0) }
    val permissionLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestMultiplePermissions(),
    ) {
        permissionRequested = true
        access = galleryAccess(context)
        reloadKey += 1
    }
    LaunchedEffect(Unit) {
        if (access == GalleryAccess.Denied) {
            permissionLauncher.launch(galleryPermissions())
        }
    }
    // 从系统设置授权后返回时重新检查权限。
    LifecycleResumeEffect(Unit) {
        access = galleryAccess(context)
        onPauseOrDispose { }
    }

    val images by produceState<List<GalleryImage>?>(null, access, reloadKey) {
        value = if (access == GalleryAccess.Denied) emptyList() else loadGalleryImages(context)
    }
    var albumId by remember { mutableStateOf<String?>(null) }
    var selected by remember { mutableStateOf(listOf<GalleryImage>()) }
    // 预览的图片列表（当前相册或已选图片）与起始位置。
    var preview by remember { mutableStateOf<Pair<List<GalleryImage>, Int>?>(null) }

    val allImages = images.orEmpty()
    val albums = remember(allImages) {
        val grouped = allImages.groupBy { it.bucketId }
        listOf(GalleryAlbum(null, "全部图片", allImages.size)) + grouped.map { (id, items) ->
            GalleryAlbum(id, items.first().bucketName ?: "未命名相册", items.size)
        }
    }
    val visibleImages = remember(allImages, albumId) {
        if (albumId == null) allImages else allImages.filter { it.bucketId == albumId }
    }

    val toggle: (GalleryImage) -> Unit = { image ->
        selected = when {
            selected.any { it.id == image.id } -> selected.filterNot { it.id == image.id }
            selected.size >= maxSelection -> {
                Toast.makeText(context, "最多还能选择 $maxSelection 张", Toast.LENGTH_SHORT).show()
                selected
            }
            else -> selected + image
        }
    }
    val selectionOrder: (GalleryImage) -> Int? = { image ->
        selected.indexOfFirst { it.id == image.id }.takeIf { it >= 0 }?.plus(1)
    }
    val confirm = { onConfirm(selected.map { it.uri }) }

    Dialog(
        onDismissRequest = { if (preview != null) preview = null else onDismiss() },
        properties = DialogProperties(
            usePlatformDefaultWidth = false,
            decorFitsSystemWindows = false,
        ),
    ) {
        FullScreenDialogWindow(
            lightSystemBars = preview == null && MaterialTheme.colorScheme.surface.luminance() > 0.5f,
        )
        Box(
            modifier = Modifier
                .fillMaxSize()
                .background(MaterialTheme.colorScheme.surface)
                .semantics { testTagsAsResourceId = true }
                .testTag("agent.gallery"),
        ) {
            Column(modifier = Modifier.fillMaxSize()) {
                GalleryTopBar(
                    albums = albums,
                    albumId = albumId,
                    onSelectAlbum = { albumId = it },
                    onClose = onDismiss,
                )
                if (access == GalleryAccess.Partial) {
                    PartialAccessBanner(onManage = { permissionLauncher.launch(galleryPermissions()) })
                }
                Box(modifier = Modifier.weight(1f).fillMaxWidth()) {
                    when {
                        access == GalleryAccess.Denied && permissionRequested -> GalleryDeniedState(
                            onUseSystemPicker = onUseSystemPicker,
                            onOpenSettings = {
                                context.startActivity(
                                    Intent(
                                        Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                                        Uri.fromParts("package", context.packageName, null),
                                    ),
                                )
                            },
                        )
                        access == GalleryAccess.Denied || images == null -> Box(
                            modifier = Modifier.fillMaxSize(),
                            contentAlignment = Alignment.Center,
                        ) {
                            CircularProgressIndicator(modifier = Modifier.size(28.dp), strokeWidth = 2.dp)
                        }
                        visibleImages.isEmpty() -> Box(
                            modifier = Modifier.fillMaxSize().padding(SpacingMd),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text("没有可选择的图片（支持 JPG / PNG / WebP / GIF）", color = MaterialTheme.colorScheme.onSurfaceVariant)
                        }
                        else -> LazyVerticalGrid(
                            columns = GridCells.Adaptive(minSize = 96.dp),
                            modifier = Modifier.fillMaxSize().testTag("agent.gallery.grid"),
                            contentPadding = PaddingValues(2.dp),
                            horizontalArrangement = Arrangement.spacedBy(2.dp),
                            verticalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            itemsIndexed(visibleImages, key = { _, image -> image.id }) { index, image ->
                                GalleryGridCell(
                                    image = image,
                                    order = selectionOrder(image),
                                    onOpen = { preview = visibleImages to index },
                                    onToggle = { toggle(image) },
                                    modifier = Modifier.testTag("agent.gallery.item.$index"),
                                )
                            }
                        }
                    }
                }
                GalleryBottomBar(
                    selectedCount = selected.size,
                    maxSelection = maxSelection,
                    onPreviewSelected = { preview = selected to 0 },
                    onConfirm = confirm,
                )
            }

            preview?.let { (previewImages, initialIndex) ->
                GalleryPreview(
                    images = previewImages,
                    initialIndex = initialIndex,
                    selectionOrder = selectionOrder,
                    selectedCount = selected.size,
                    maxSelection = maxSelection,
                    onToggle = toggle,
                    onBack = { preview = null },
                    onConfirm = confirm,
                )
            }
        }
    }
}

@Composable
private fun GalleryTopBar(
    albums: List<GalleryAlbum>,
    albumId: String?,
    onSelectAlbum: (String?) -> Unit,
    onClose: () -> Unit,
) {
    var menuExpanded by remember { mutableStateOf(false) }
    val current = albums.firstOrNull { it.id == albumId } ?: albums.first()
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .statusBarsPadding()
            .height(56.dp)
            .padding(horizontal = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        IconButton(onClick = onClose, modifier = Modifier.testTag("agent.gallery.close")) {
            Icon(Icons.Default.Close, contentDescription = "关闭相册", tint = MaterialTheme.colorScheme.onSurface)
        }
        Box {
            Row(
                modifier = Modifier
                    .clip(RoundedCornerShape(999.dp))
                    .clickable(enabled = albums.size > 1) { menuExpanded = true }
                    .padding(start = 12.dp, end = 6.dp, top = 6.dp, bottom = 6.dp)
                    .testTag("agent.gallery.album"),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    text = current.name,
                    style = MaterialTheme.typography.titleMedium,
                    color = MaterialTheme.colorScheme.onSurface,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                if (albums.size > 1) {
                    Icon(Icons.Default.ArrowDropDown, contentDescription = "切换相册", tint = MaterialTheme.colorScheme.onSurface)
                }
            }
            DropdownMenu(expanded = menuExpanded, onDismissRequest = { menuExpanded = false }) {
                albums.forEach { album ->
                    DropdownMenuItem(
                        text = {
                            Row(horizontalArrangement = Arrangement.spacedBy(SpacingSm)) {
                                Text(album.name, color = if (album.id == albumId) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurface)
                                Text("${album.count}", color = MaterialTheme.colorScheme.onSurfaceVariant)
                            }
                        },
                        onClick = {
                            menuExpanded = false
                            onSelectAlbum(album.id)
                        },
                    )
                }
            }
        }
    }
}

@Composable
private fun PartialAccessBanner(onManage: () -> Unit) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .background(MaterialTheme.colorScheme.primaryContainer)
            .padding(start = SpacingMd, end = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            text = "仅可访问你允许的部分照片",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onPrimaryContainer,
            modifier = Modifier.weight(1f),
        )
        TextButton(onClick = onManage) { Text("管理") }
    }
}

@Composable
private fun GalleryDeniedState(
    onUseSystemPicker: () -> Unit,
    onOpenSettings: () -> Unit,
) {
    Column(
        modifier = Modifier.fillMaxSize().padding(SpacingMd),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Icon(Icons.Outlined.Image, contentDescription = null, tint = MaterialTheme.colorScheme.onSurfaceVariant, modifier = Modifier.size(40.dp))
        Spacer(modifier = Modifier.height(SpacingSm))
        Text("未获得相册权限，无法在应用内预览图片", color = MaterialTheme.colorScheme.onSurface)
        Spacer(modifier = Modifier.height(SpacingMd))
        Button(onClick = onUseSystemPicker, modifier = Modifier.testTag("agent.gallery.system-picker")) {
            Text("使用系统相册选择")
        }
        Spacer(modifier = Modifier.height(SpacingSm))
        OutlinedButton(onClick = onOpenSettings) { Text("去设置授权") }
    }
}

@Composable
private fun GalleryGridCell(
    image: GalleryImage,
    order: Int?,
    onOpen: () -> Unit,
    onToggle: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current
    val request = remember(image.uri) {
        ImageRequest.Builder(context)
            .data(image.uri)
            .size(360)
            .crossfade(true)
            .build()
    }
    Box(
        modifier = modifier
            .aspectRatio(1f)
            .background(MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.12f))
            .clickable(onClick = onOpen)
            .semantics { contentDescription = "图片，点击查看大图" },
    ) {
        AsyncImage(
            model = request,
            contentDescription = null,
            contentScale = ContentScale.Crop,
            modifier = Modifier.fillMaxSize(),
        )
        if (order != null) {
            Box(modifier = Modifier.fillMaxSize().background(Color.Black.copy(alpha = 0.28f)))
        }
        Box(
            modifier = Modifier
                .align(Alignment.TopEnd)
                .size(40.dp)
                .clickable(onClick = onToggle)
                .semantics { contentDescription = if (order != null) "取消选择" else "选择" }
                .testTag("agent.gallery.toggle"),
            contentAlignment = Alignment.Center,
        ) {
            SelectionBadge(order = order, size = 24.dp)
        }
    }
}

@Composable
private fun SelectionBadge(order: Int?, size: Dp) {
    Box(
        modifier = Modifier
            .size(size)
            .clip(CircleShape)
            .background(if (order != null) Primary else Color.Black.copy(alpha = 0.22f))
            .border(1.5.dp, Color.White, CircleShape),
        contentAlignment = Alignment.Center,
    ) {
        if (order != null) {
            Text(
                text = "$order",
                color = Color.White,
                fontSize = (size.value * 0.5f).sp,
                fontWeight = FontWeight.SemiBold,
            )
        }
    }
}

@Composable
private fun GalleryBottomBar(
    selectedCount: Int,
    maxSelection: Int,
    onPreviewSelected: () -> Unit,
    onConfirm: () -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .background(MaterialTheme.colorScheme.surface)
            .navigationBarsPadding()
            .padding(horizontal = SpacingMd, vertical = SpacingSm),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        TextButton(
            onClick = onPreviewSelected,
            enabled = selectedCount > 0,
            modifier = Modifier.testTag("agent.gallery.preview-selected"),
        ) {
            Text(if (selectedCount > 0) "预览($selectedCount)" else "预览")
        }
        Spacer(modifier = Modifier.weight(1f))
        Button(
            onClick = onConfirm,
            enabled = selectedCount > 0,
            modifier = Modifier.testTag("agent.gallery.confirm"),
        ) {
            Text(if (selectedCount > 0) "完成($selectedCount/$maxSelection)" else "完成")
        }
    }
}

@Composable
private fun GalleryPreview(
    images: List<GalleryImage>,
    initialIndex: Int,
    selectionOrder: (GalleryImage) -> Int?,
    selectedCount: Int,
    maxSelection: Int,
    onToggle: (GalleryImage) -> Unit,
    onBack: () -> Unit,
    onConfirm: () -> Unit,
) {
    if (images.isEmpty()) return
    val pagerState = rememberPagerState(initialPage = initialIndex.coerceIn(0, images.lastIndex)) { images.size }
    val current = images[pagerState.currentPage.coerceIn(0, images.lastIndex)]
    val currentOrder = selectionOrder(current)
    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(Color.Black)
            .testTag("agent.gallery.preview"),
    ) {
        HorizontalPager(
            state = pagerState,
            key = { images[it].id },
            beyondViewportPageCount = 1,
            modifier = Modifier.fillMaxSize(),
        ) { page ->
            ZoomableGalleryImage(
                uri = images[page].uri,
                isCurrentPage = page == pagerState.currentPage,
            )
        }
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(Color.Black.copy(alpha = 0.45f))
                .statusBarsPadding()
                .height(56.dp)
                .padding(horizontal = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            IconButton(onClick = onBack, modifier = Modifier.testTag("agent.gallery.preview.back")) {
                Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "返回", tint = Color.White)
            }
            Text(
                text = "${pagerState.currentPage + 1}/${images.size}",
                color = Color.White,
                style = MaterialTheme.typography.titleMedium,
                modifier = Modifier.weight(1f).testTag("agent.gallery.preview.index"),
            )
            Row(
                modifier = Modifier
                    .clip(RoundedCornerShape(999.dp))
                    .clickable { onToggle(current) }
                    .padding(horizontal = 12.dp, vertical = 8.dp)
                    .semantics { contentDescription = if (currentOrder != null) "取消选择" else "选择" }
                    .testTag("agent.gallery.preview.toggle"),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                SelectionBadge(order = currentOrder, size = 24.dp)
                Spacer(modifier = Modifier.width(6.dp))
                Text("选择", color = Color.White)
            }
        }
        Row(
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .fillMaxWidth()
                .background(Color.Black.copy(alpha = 0.45f))
                .navigationBarsPadding()
                .padding(horizontal = SpacingMd, vertical = SpacingSm),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Spacer(modifier = Modifier.weight(1f))
            Button(
                onClick = onConfirm,
                enabled = selectedCount > 0,
                modifier = Modifier.testTag("agent.gallery.preview.confirm"),
            ) {
                Text(if (selectedCount > 0) "完成($selectedCount/$maxSelection)" else "完成")
            }
        }
    }
}

@Composable
private fun ZoomableGalleryImage(uri: Uri, isCurrentPage: Boolean) {
    var scale by remember { mutableFloatStateOf(1f) }
    var offset by remember { mutableStateOf(Offset.Zero) }
    LaunchedEffect(isCurrentPage) {
        if (!isCurrentPage) {
            scale = 1f
            offset = Offset.Zero
        }
    }
    val doubleTapScale = 2.5f
    BoxWithConstraints(
        modifier = Modifier
            .fillMaxSize()
            .clipToBounds(),
        contentAlignment = Alignment.Center,
    ) {
        val density = LocalDensity.current
        val widthPx = with(density) { maxWidth.toPx() }
        val heightPx = with(density) { maxHeight.toPx() }
        fun clamp(value: Offset, forScale: Float): Offset {
            val maxX = widthPx * (forScale - 1f) / 2f
            val maxY = heightPx * (forScale - 1f) / 2f
            return Offset(value.x.coerceIn(-maxX, maxX), value.y.coerceIn(-maxY, maxY))
        }
        AsyncImage(
            model = uri,
            contentDescription = "图片大图",
            contentScale = ContentScale.Fit,
            modifier = Modifier
                .fillMaxSize()
                .pointerInput(Unit) {
                    detectTapGestures(
                        onDoubleTap = {
                            if (scale > 1f) {
                                scale = 1f
                                offset = Offset.Zero
                            } else {
                                scale = doubleTapScale
                            }
                        },
                    )
                }
                // 未放大时单指拖动不消费，交给 HorizontalPager 翻页；双指或已放大时处理缩放与平移。
                .pointerInput(Unit) {
                    awaitEachGesture {
                        awaitFirstDown(requireUnconsumed = false)
                        do {
                            val event = awaitPointerEvent()
                            val pressedCount = event.changes.count { it.pressed }
                            if (pressedCount >= 2 || scale > 1f) {
                                val nextScale = (scale * event.calculateZoom()).coerceIn(1f, 5f)
                                offset = if (nextScale > 1f) clamp(offset + event.calculatePan(), nextScale) else Offset.Zero
                                scale = nextScale
                                event.changes.forEach { if (it.positionChanged()) it.consume() }
                            }
                        } while (event.changes.any { it.pressed })
                    }
                }
                .graphicsLayer(
                    scaleX = scale,
                    scaleY = scale,
                    translationX = offset.x,
                    translationY = offset.y,
                ),
        )
    }
}
