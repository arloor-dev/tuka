package com.arloor.tuka.feature.agent

import android.Manifest
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.drawable.BitmapDrawable
import android.graphics.drawable.Drawable
import android.net.Uri
import android.os.Build
import android.provider.OpenableColumns
import android.widget.Toast
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.spring
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.content.MediaType
import androidx.compose.foundation.content.TransferableContent
import androidx.compose.foundation.content.consume
import androidx.compose.foundation.content.contentReceiver
import androidx.compose.foundation.content.hasMediaType
import androidx.compose.foundation.gestures.detectTransformGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.collectIsDraggedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.wrapContentWidth
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.input.TextFieldLineLimits
import androidx.compose.foundation.text.input.clearText
import androidx.compose.foundation.text.input.rememberTextFieldState
import androidx.compose.foundation.text.input.setTextAndPlaceCursorAtEnd
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.ExperimentalMaterialApi
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.ArrowUpward
import androidx.compose.material.icons.filled.AutoAwesome
import androidx.compose.material.icons.filled.Build
import androidx.compose.material.icons.filled.ChatBubbleOutline
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Code
import androidx.compose.material.icons.filled.Computer
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Edit
import androidx.compose.material.icons.filled.FolderOpen
import androidx.compose.material.icons.filled.Hub
import androidx.compose.material.icons.filled.Image
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.Menu
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Public
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Terminal
import androidx.compose.material.icons.filled.Star
import androidx.compose.material.icons.filled.StarBorder
import androidx.compose.material.icons.filled.WarningAmber
import androidx.compose.material.icons.outlined.AttachFile
import androidx.compose.material.icons.outlined.Compress
import androidx.compose.material.icons.outlined.Image
import androidx.compose.material.icons.outlined.PhotoCamera
import androidx.compose.material.icons.outlined.Lightbulb
import androidx.compose.material3.HorizontalDivider
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntRect
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.window.PopupPositionProvider
import androidx.compose.material.pullrefresh.PullRefreshIndicator
import androidx.compose.material.pullrefresh.pullRefresh
import androidx.compose.material.pullrefresh.rememberPullRefreshState
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SheetValue
import androidx.compose.material3.SmallFloatingActionButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.withFrameNanos
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size as ComposeSize
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.drawIntoCanvas
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.nativeCanvas
import androidx.compose.ui.graphics.painter.BitmapPainter
import androidx.compose.ui.graphics.painter.Painter
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.Popup
import androidx.compose.ui.window.PopupProperties
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import androidx.lifecycle.compose.LifecycleStartEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle as collectState
import coil.compose.SubcomposeAsyncImage
import coil.imageLoader
import coil.request.ErrorResult
import coil.request.ImageRequest
import coil.request.SuccessResult
import coil.size.Size
import com.arloor.tuka.core.agent.AgentAttachmentDownloader
import com.arloor.tuka.core.agent.AgentCacheAnomaly
import com.arloor.tuka.core.agent.AgentCompatibilityNotice
import com.arloor.tuka.core.agent.AgentChatModel
import com.arloor.tuka.core.agent.AgentEarlyToolResult
import com.arloor.tuka.core.agent.AgentEvent
import com.arloor.tuka.core.agent.AgentProviderCatalogResponse
import com.arloor.tuka.core.agent.AgentImageProxy
import com.arloor.tuka.core.agent.ImageDimension
import com.arloor.tuka.core.agent.ResolvedAgentAssetKind
import com.arloor.tuka.core.agent.AgentPart
import com.arloor.tuka.core.agent.AgentQuestionAnswer
import com.arloor.tuka.core.agent.AsyncTaskView
import com.arloor.tuka.core.agent.HostedToolKind
import com.arloor.tuka.core.agent.TukaTarget
import com.arloor.tuka.core.agent.agentHostedToolKind
import com.arloor.tuka.core.agent.agentHostedToolStatusFailed
import com.arloor.tuka.core.agent.agentHostedToolStatusLabel
import com.arloor.tuka.core.agent.agentHostedToolStatusSucceeded
import com.arloor.tuka.core.agent.agentHostedToolStatusTerminal
import com.arloor.tuka.core.agent.agentImageMimeType
import com.arloor.tuka.core.agent.ChatSession
import com.arloor.tuka.core.agent.AgentProject
import com.arloor.tuka.core.agent.DEFAULT_PROJECT_NAME
import com.arloor.tuka.core.agent.projectDisplayName
import com.arloor.tuka.core.agent.rootHint
import com.arloor.tuka.core.agent.agentModelIcon
import com.arloor.tuka.core.agent.sourceLabel
import com.arloor.tuka.core.agent.agentModelLabel
import com.arloor.tuka.core.agent.agentModelSubtitle
import com.arloor.tuka.core.agent.agentThinkingLevelLabel
import com.arloor.tuka.ui.Background
import com.arloor.tuka.ui.BannerTone
import com.arloor.tuka.ui.Border
import com.arloor.tuka.ui.Card
import com.arloor.tuka.ui.CardVariant
import com.arloor.tuka.ui.Danger
import com.arloor.tuka.ui.LoadingSpinner
import com.arloor.tuka.ui.LoadingState
import com.arloor.tuka.ui.LocalStockColors
import com.arloor.tuka.ui.NoticeBanner
import com.arloor.tuka.ui.PageHorizontalPadding
import com.arloor.tuka.ui.Primary
import com.arloor.tuka.ui.PrimaryContainer
import com.arloor.tuka.ui.PrimaryPressed
import com.arloor.tuka.ui.SpacingMd
import com.arloor.tuka.ui.SpacingLg
import com.arloor.tuka.ui.SpacingSm
import com.arloor.tuka.ui.SpacingXs
import com.arloor.tuka.ui.Success
import com.arloor.tuka.ui.SyncExpandedBottomSheetOnHeightChange
import com.arloor.tuka.ui.TextMuted
import com.arloor.tuka.ui.TextPrimary
import com.arloor.tuka.ui.TextSubtle
import com.arloor.tuka.ui.agentModelIconTint
import com.arloor.tuka.ui.computePulseAlpha
import com.arloor.tuka.ui.rememberContinuousElapsedMillis
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.JsonPrimitive
import kotlin.math.abs
import java.io.File

@Composable
fun AgentDrawerSheetContent(
    viewModel: AgentViewModel,
    drawerVisible: Boolean = true,
    onCloseDrawer: () -> Unit,
) {
    val uiState by viewModel.uiState.collectState()
    var renameTarget by remember { mutableStateOf<ChatSession?>(null) }
    var deleteTarget by remember { mutableStateOf<ChatSession?>(null) }
    var unstarTarget by remember { mutableStateOf<ChatSession?>(null) }
    var targetManagerOpen by remember { mutableStateOf(false) }

    AgentSessionDrawer(
        uiState = uiState,
        drawerVisible = drawerVisible,
        onNewChat = {
            viewModel.startNewConversation()
            onCloseDrawer()
        },
        onRefresh = {
            if (uiState.connectionState == TukaConnectionState.OFFLINE ||
                uiState.connectionState == TukaConnectionState.AUTH_ERROR
            ) {
                viewModel.retryConnection()
            } else {
                viewModel.loadSessions()
            }
        },
        onRetryConnection = viewModel::retryConnection,
        onOpenTargetManager = { targetManagerOpen = true },
        onLoadMore = viewModel::loadMoreSessions,
        onQueryChange = viewModel::setSessionQuery,
        onStarredOnlyChange = viewModel::setStarredOnly,
        onSelect = { sessionId ->
            viewModel.selectSession(sessionId)
            onCloseDrawer()
        },
        onRename = { renameTarget = it },
        onDelete = { deleteTarget = it },
        onToggleStarred = { session ->
            if (session.starred) {
                unstarTarget = session
            } else {
                viewModel.setSessionStarred(session.id, true)
            }
        },
    )

    if (targetManagerOpen) {
        TukaTargetManagerSheet(
            targets = uiState.targets,
            activeTargetId = uiState.activeTarget.id,
            healthByTargetId = uiState.targetHealthById,
            onRefreshHealth = viewModel::probeAllTargets,
            onCancelRefreshHealth = viewModel::cancelProbeAllTargets,
            onSelectTarget = viewModel::selectTarget,
            onSaveTarget = viewModel::upsertTarget,
            onDeleteTarget = viewModel::deleteTarget,
            onTestTarget = viewModel::testTarget,
            onDismiss = { targetManagerOpen = false },
        )
    }

    renameTarget?.let { target ->
        RenameSessionDialog(
            session = target,
            onDismiss = { renameTarget = null },
            onConfirm = { title ->
                renameTarget = null
                viewModel.renameSession(target.id, title)
            },
        )
    }

    deleteTarget?.let { target ->
        val shared = uiState.capabilities?.features?.sessionRunsV1 == true
        var preview by remember(target.id, uiState.activeTarget.id) { mutableStateOf<Pair<com.arloor.tuka.core.agent.RunSnapshot, List<com.arloor.tuka.core.agent.SideChatListItem>>?>(null) }
        var failed by remember(target.id) { mutableStateOf(false) }
        LaunchedEffect(target.id, uiState.activeTarget.id, shared) {
            if (shared) runCatching { viewModel.deletionPreview(target.id) }.onSuccess { preview = it }.onFailure { failed = true }
        }
        val childPending = preview?.second.orEmpty().sumOf { it.queueDepth }
        val detail = when {
            !shared -> ""
            failed -> "无法读取队列，请重新确认。"
            preview == null -> "正在核对侧聊和队列…"
            childPending > 0 -> "请先处理侧聊中的 $childPending 条待发消息。"
            else -> "同时清除 ${preview?.second?.size} 个侧聊和 ${preview?.first?.queue?.size} 条待发消息。"
        }
        AlertDialog(
            onDismissRequest = { deleteTarget = null },
            title = { Text("删除这段对话？") },
            text = {
                Text("「${target.title.ifBlank { EMPTY_SESSION_TITLE }}」及其中的所有消息都将被永久删除，已保存的 Artifact 文件仍保留。$detail")
            },
            confirmButton = {
                TextButton(
                    enabled = !shared || (preview != null && childPending == 0),
                    onClick = {
                        deleteTarget = null
                        viewModel.deleteSession(target.id, preview?.first)
                    },
                ) {
                    Text("删除对话", color = Danger)
                }
            },
            dismissButton = {
                TextButton(onClick = { deleteTarget = null }) {
                    Text("取消")
                }
            },
        )
    }

    unstarTarget?.let { target ->
        AlertDialog(
            onDismissRequest = { unstarTarget = null },
            title = { Text("取消收藏这段对话？") },
            text = {
                Text("「${target.title.ifBlank { EMPTY_SESSION_TITLE }}」将从收藏列表中移除，对话本身不会被删除。")
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        unstarTarget = null
                        viewModel.setSessionStarred(target.id, false)
                    },
                ) {
                    Text("取消收藏")
                }
            },
            dismissButton = {
                TextButton(onClick = { unstarTarget = null }) {
                    Text("取消")
                }
            },
        )
    }
}

/**
 * AI 助手单页:默认展示新对话,会话列表通过左上角按钮以抽屉展开并支持搜索,
 * 交互对照 Web 端 app/routes/agent.tsx。
 */
@Composable
fun AgentScreen(
    viewModel: AgentViewModel,
    attachmentDownloader: AgentAttachmentDownloader,
    onOpenDrawer: () -> Unit = {},
) {
    val uiState by viewModel.uiState.collectState()
    LaunchedEffect(uiState.activeTarget.id, uiState.capabilities?.bootId, uiState.capabilities?.features?.sessionRunsV1) {
        viewModel.reconcileOperations()
    }
    LaunchedEffect(uiState.activeSessionId, uiState.capabilities?.bootId, uiState.running, uiState.queuedMessages.isNotEmpty()) {
        do {
            viewModel.refreshRunState()
            kotlinx.coroutines.delay(5000)
        } while (uiState.running || uiState.queuedMessages.isNotEmpty())
    }
    val scope = rememberCoroutineScope()
    var targetManagerOpen by remember { mutableStateOf(false) }

    // 回前台时对齐服务端并开启前台健康保活；切后台或切离本页时停止前台心跳。
    LifecycleStartEffect(Unit) {
        viewModel.onForeground()
        onStopOrDispose {
            viewModel.onBackground()
        }
    }

    // 登录态下首次进入请求通知权限(API 33+),用于前台服务通知;
    // 结果忽略——拒绝也能跑前台服务,只是通知不可见。
    val context = LocalContext.current
    // 逐个按顺序读取，保证附件顺序与用户选择顺序一致。
    val handleAttachmentsSelected: (List<Uri>) -> Unit = { uris ->
        scope.launch {
            uris.take(MAX_AGENT_ATTACHMENTS).forEach { uri ->
                val selected = withContext(Dispatchers.IO) {
                    runCatching {
                        var size: Long? = null
                        val declaredMimeType = context.contentResolver.getType(uri)
                        val name = context.contentResolver.query(
                            uri,
                            arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE),
                            null,
                            null,
                            null,
                        )?.use { cursor ->
                            if (cursor.moveToFirst()) {
                                val sizeIndex = cursor.getColumnIndex(OpenableColumns.SIZE)
                                if (sizeIndex >= 0 && !cursor.isNull(sizeIndex)) size = cursor.getLong(sizeIndex)
                                val nameIndex = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                                if (nameIndex >= 0) cursor.getString(nameIndex) else null
                            } else {
                                null
                            }
                        } ?: when (declaredMimeType?.lowercase()) {
                            "image/jpeg" -> "image-${System.currentTimeMillis()}.jpg"
                            "image/png" -> "image-${System.currentTimeMillis()}.png"
                            "image/webp" -> "image-${System.currentTimeMillis()}.webp"
                            "image/gif" -> "image-${System.currentTimeMillis()}.gif"
                            else -> "file-${System.currentTimeMillis()}.txt"
                        }
                        val bytes = if (size != null && size!! > 10 * 1024 * 1024) {
                            null
                        } else {
                            context.contentResolver.openInputStream(uri)?.use { it.readBytes() }
                        }
                        AttachmentSelection(name, declaredMimeType, size, bytes)
                    }.getOrNull()
                }
                if (selected == null) {
                    Toast.makeText(context, "无法读取附件", Toast.LENGTH_SHORT).show()
                    return@forEach
                }
                val bytes = selected.bytes
                val imageMimeType = agentImageMimeType(selected.name, selected.declaredMimeType)
                when {
                    selected.size != null && selected.size > 10 * 1024 * 1024 ->
                        Toast.makeText(context, "附件不能超过 10 MiB", Toast.LENGTH_SHORT).show()
                    bytes == null -> Toast.makeText(context, "无法读取附件", Toast.LENGTH_SHORT).show()
                    bytes.size > 10 * 1024 * 1024 -> Toast.makeText(context, "附件不能超过 10 MiB", Toast.LENGTH_SHORT).show()
                    imageMimeType != null -> viewModel.addImage(selected.name, imageMimeType, bytes)
                    else -> viewModel.addFile(selected.name, bytes)
                }
            }
        }
    }
    val imagePicker = rememberLauncherForActivityResult(
        ActivityResultContracts.PickMultipleVisualMedia(maxItems = 4),
        handleAttachmentsSelected,
    )
    val attachmentPicker = rememberLauncherForActivityResult(
        ActivityResultContracts.OpenMultipleDocuments(),
        handleAttachmentsSelected,
    )
    var galleryPickerVisible by remember { mutableStateOf(false) }
    val pendingCameraUri = remember { mutableStateOf<Uri?>(null) }
    val takePictureLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.TakePicture(),
    ) { success ->
        val uri = pendingCameraUri.value
        pendingCameraUri.value = null
        if (success && uri != null) {
            handleAttachmentsSelected(listOf(uri))
        }
    }
    val launchCamera: () -> Unit = {
        val photoFile = File(context.cacheDir, "camera/capture-${System.currentTimeMillis()}.jpg")
        photoFile.parentFile?.mkdirs()
        val uri = FileProvider.getUriForFile(
            context,
            "${context.packageName}.fileprovider",
            photoFile,
        )
        pendingCameraUri.value = uri
        takePictureLauncher.launch(uri)
    }
    val cameraPermissionLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { granted ->
        if (granted) {
            launchCamera()
        } else {
            Toast.makeText(context, "需要相机权限才能拍照", Toast.LENGTH_SHORT).show()
        }
    }
    val notificationPermissionLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { }
    LaunchedEffect(Unit) {
        val granted = ContextCompat.checkSelfPermission(
            context,
            Manifest.permission.POST_NOTIFICATIONS,
        ) == PackageManager.PERMISSION_GRANTED
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && !granted) {
            notificationPermissionLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
    }

    val taskLabels = remember(uiState.activeTarget, uiState.activeSessionId) { mutableStateMapOf<String, String>() }
    val knownTasks = remember(uiState.activeTarget, uiState.activeSessionId) { mutableStateMapOf<String, AsyncTaskView>() }
    var requestedBackgroundTaskId by remember(uiState.activeTarget, uiState.activeSessionId) { mutableStateOf<String?>(null) }
    var requestedForegroundShell by remember(uiState.activeTarget, uiState.activeSessionId) { mutableStateOf<ForegroundShellRequest?>(null) }
    var backgroundTaskCount by remember(uiState.activeTarget, uiState.activeSessionId) { mutableIntStateOf(0) }
    androidx.compose.runtime.CompositionLocalProvider(
        LocalTaskLabels provides taskLabels,
        LocalKnownTasksById provides knownTasks,
        LocalOpenBackgroundTask provides { taskId -> requestedBackgroundTaskId = taskId },
        LocalOpenForegroundShell provides { req -> requestedForegroundShell = req },
    ) {
    AgentChatContent(
        uiState = uiState,
        memory = viewModel.composerMemory,
        onOpenDrawer = onOpenDrawer,
        onOpenTargetManager = { targetManagerOpen = true },
        onRetryConnection = viewModel::retryConnection,
        onNewChat = viewModel::startNewConversation,
        onConsumePendingPrompt = viewModel::consumePendingComposerPrompt,
        sideAction = viewModel::sideAction,
        queueAction = { action, id -> viewModel.queueAction(action, id) },
        onSend = viewModel::send,
        onSteer = viewModel::steerActiveRun,
        onStop = viewModel::stopGeneration,
        codingSession = viewModel::codingSession,
        onStopBackgroundTask = { taskId ->
            val sid = uiState.activeSessionId
            if (!sid.isNullOrBlank()) {
                scope.launch {
                    runCatching { viewModel.stopTask(uiState.activeTarget, sid, taskId) }
                }
            }
        },
        backgroundTaskCount = backgroundTaskCount,
        onOpenBackgroundTasks = { requestedBackgroundTaskId = OPEN_BACKGROUND_TASK_LIST },
        asyncCards = { showShots ->
            val sid = uiState.activeSessionId
            if (sid != null && uiState.capabilities?.features?.asyncTasksV1 == true) {
                androidx.compose.runtime.key(uiState.activeTarget, sid) {
                    AsyncTaskCards(
                        vm = viewModel,
                        target = uiState.activeTarget,
                        sid = sid,
                        labels = taskLabels,
                        knownTasks = knownTasks,
                        showShots = showShots,
                        requestedTaskId = requestedBackgroundTaskId,
                        onConsumeRequestedTask = { requestedBackgroundTaskId = null },
                        foregroundShell = requestedForegroundShell,
                        onConsumeForegroundShell = { requestedForegroundShell = null },
                        onTaskCountChanged = { total, _ -> backgroundTaskCount = total },
                    )
                }
            }
        },
        onRollback = viewModel::rollbackTurn,
        onDismissError = viewModel::dismissStreamError,
        onSelectModel = viewModel::selectModel,
        onLoadModelCatalog = viewModel::loadModelCatalog,
        onSelectChatModel = viewModel::selectChatModel,
        onSelectThinkingLevel = viewModel::selectThinkingLevel,
        onSelectProject = viewModel::selectProject,
        onAttachImage = { galleryPickerVisible = true },
        onPasteImages = handleAttachmentsSelected,
        onAttachFile = {
            attachmentPicker.launch(arrayOf("*/*"))
        },
        onAttachCamera = {
            val granted = ContextCompat.checkSelfPermission(
                context,
                Manifest.permission.CAMERA,
            ) == PackageManager.PERMISSION_GRANTED
            if (granted) {
                launchCamera()
            } else {
                cameraPermissionLauncher.launch(Manifest.permission.CAMERA)
            }
        },
        onCompact = {
            viewModel.compactActiveSession { result ->
                result.onFailure { err ->
                    Toast.makeText(
                        context,
                        err.message ?: "手动压缩上下文失败",
                        Toast.LENGTH_SHORT,
                    ).show()
                }
            }
        },
        onRemoveImage = viewModel::removeImage,
        onRemoveFile = viewModel::removeFile,
        onOpenFile = { rawUrl, name, mimeType ->
            scope.launch {
                attachmentDownloader.downloadAndOpen(
                    rawUrl = rawUrl,
                    displayName = name,
                    mimeType = mimeType,
                    sessionId = uiState.activeSessionId,
                ).onFailure { err ->
                    Toast.makeText(context, err.message ?: "无法打开附件", Toast.LENGTH_SHORT).show()
                }
            }
        },
        onAnswerQuestion = { answers ->
            viewModel.answerPendingQuestion(status = "answered", answers = answers)
        },
        onDismissQuestion = {
            viewModel.answerPendingQuestion(status = "dismissed")
        },
        onBeginQueuedMessageEdit = viewModel::beginQueuedMessageEdit,
        onCancelQueuedMessageEdit = viewModel::cancelQueuedMessageEdit,
        onUpdateQueuedMessage = viewModel::updateQueuedMessage,
        onDeleteQueuedMessage = viewModel::deleteQueuedMessage,
    )
    }

    if (galleryPickerVisible) {
        val usedSlots = uiState.pendingImages.size + uiState.pendingFiles.size + uiState.imageUploadsInProgress
        AgentGalleryPicker(
            maxSelection = (MAX_AGENT_ATTACHMENTS - usedSlots).coerceAtLeast(1),
            onDismiss = { galleryPickerVisible = false },
            onConfirm = { uris ->
                galleryPickerVisible = false
                handleAttachmentsSelected(uris)
            },
            onUseSystemPicker = {
                galleryPickerVisible = false
                imagePicker.launch(
                    PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly),
                )
            },
        )
    }

    if (targetManagerOpen) {
        TukaTargetManagerSheet(
            targets = uiState.targets,
            activeTargetId = uiState.activeTarget.id,
            healthByTargetId = uiState.targetHealthById,
            onRefreshHealth = viewModel::probeAllTargets,
            onCancelRefreshHealth = viewModel::cancelProbeAllTargets,
            onSelectTarget = viewModel::selectTarget,
            onSaveTarget = viewModel::upsertTarget,
            onDeleteTarget = viewModel::deleteTarget,
            onTestTarget = viewModel::testTarget,
            onDismiss = { targetManagerOpen = false },
        )
    }
}

private data class AttachmentSelection(
    val name: String,
    val declaredMimeType: String?,
    val size: Long?,
    val bytes: ByteArray?,
)

/**
 * 输入框收到剪贴板粘贴、输入法插图或拖放内容时，取出其中的图片走附件上传；
 * 返回剩余内容（如文字）交给输入框按纯文本插入。
 */
@OptIn(ExperimentalFoundationApi::class)
private fun receivePastedImages(
    content: TransferableContent,
    context: android.content.Context,
    supportsImages: Boolean,
    remainingSlots: Int,
    onImages: (List<Uri>) -> Unit,
): TransferableContent? {
    if (!content.hasMediaType(MediaType.Image)) return content
    val clipImageType = (0 until content.clipMetadata.clipDescription.mimeTypeCount)
        .map { content.clipMetadata.clipDescription.getMimeType(it) }
        .firstOrNull { it.startsWith("image/") }
    val uris = mutableListOf<Uri>()
    val remaining = content.consume { item ->
        val uri = item.uri ?: return@consume false
        val type = context.contentResolver.getType(uri) ?: clipImageType
        (type?.startsWith("image/") == true).also { isImage -> if (isImage) uris += uri }
    }
    if (uris.isEmpty()) return remaining
    when {
        !supportsImages -> Toast.makeText(context, "当前模型不支持图片，请切换模型后再粘贴", Toast.LENGTH_SHORT).show()
        remainingSlots <= 0 -> Toast.makeText(context, "每轮最多添加 $MAX_AGENT_ATTACHMENTS 个附件", Toast.LENGTH_SHORT).show()
        else -> {
            if (uris.size > remainingSlots) {
                Toast.makeText(context, "最多还能添加 $remainingSlots 个附件", Toast.LENGTH_SHORT).show()
            }
            onImages(uris.take(remainingSlots))
        }
    }
    return remaining
}

@OptIn(ExperimentalMaterialApi::class)
@Composable
internal fun AgentSessionDrawer(
    uiState: AgentUiState,
    drawerVisible: Boolean,
    onNewChat: () -> Unit,
    onRefresh: () -> Unit,
    onRetryConnection: () -> Unit,
    onOpenTargetManager: () -> Unit,
    onLoadMore: () -> Unit,
    onQueryChange: (String) -> Unit,
    onStarredOnlyChange: (Boolean) -> Unit,
    onSelect: (String) -> Unit,
    onRename: (ChatSession) -> Unit,
    onDelete: (ChatSession) -> Unit,
    onToggleStarred: (ChatSession) -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(horizontal = SpacingMd),
    ) {
        Spacer(modifier = Modifier.height(SpacingXs))
        Button(onClick = onNewChat, modifier = Modifier.fillMaxWidth()) {
            Icon(Icons.Default.Add, contentDescription = null, modifier = Modifier.size(18.dp))
            Spacer(modifier = Modifier.width(SpacingXs))
            Text("新建对话")
        }

        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(top = SpacingMd, bottom = SpacingSm),
            horizontalArrangement = Arrangement.spacedBy(SpacingXs),
        ) {
            SessionFilterChip(
                label = "全部",
                selected = !uiState.starredOnly,
                onClick = { onStarredOnlyChange(false) },
                testTag = "agent.session.filter.all",
            )
            SessionFilterChip(
                label = "收藏",
                selected = uiState.starredOnly,
                onClick = { onStarredOnlyChange(true) },
                testTag = "agent.session.filter.starred",
                icon = if (uiState.starredOnly) Icons.Filled.Star else Icons.Filled.StarBorder,
            )
        }

        if (uiState.sessions.isNotEmpty() || uiState.sessionQuery.isNotEmpty() || uiState.starredOnly) {
            OutlinedTextField(
                value = uiState.sessionQuery,
                onValueChange = onQueryChange,
                modifier = Modifier.fillMaxWidth(),
                placeholder = { Text("搜索对话") },
                singleLine = true,
                leadingIcon = {
                    Icon(
                        Icons.Default.Search,
                        contentDescription = null,
                        modifier = Modifier.size(20.dp),
                    )
                },
                trailingIcon = {
                    if (uiState.sessionQuery.isNotEmpty()) {
                        IconButton(onClick = { onQueryChange("") }) {
                            Icon(
                                Icons.Default.Close,
                                contentDescription = "清除搜索",
                                modifier = Modifier.size(18.dp),
                            )
                        }
                    }
                },
            )
        }

        val filtered = uiState.filteredSessions
        val sessionListState = rememberLazyListState()
        val pullRefreshState = rememberPullRefreshState(
            refreshing = uiState.sessionsLoading,
            onRefresh = onRefresh,
        )
        val firstSessionId = filtered.firstOrNull()?.id
        LaunchedEffect(uiState.activeSessionId, firstSessionId) {
            if (uiState.activeSessionId != null && uiState.activeSessionId == firstSessionId) {
                sessionListState.requestScrollToItem(0)
            }
        }
        Box(
            modifier = Modifier
                .weight(1f)
                .pullRefresh(pullRefreshState),
        ) {
            when {
                uiState.targets.isEmpty() -> {
                    DrawerEmptyHint(
                        icon = Icons.Default.ChatBubbleOutline,
                        title = "尚未配置 Tuka 目标",
                        detail = "连接实例后，在这里查看对话。",
                    )
                }
                uiState.sessionsLoading && uiState.sessions.isEmpty() -> {
                    LoadingState("正在加载会话...", animating = drawerVisible)
                }
                uiState.sessions.isEmpty() &&
                    (uiState.connectionState == TukaConnectionState.OFFLINE ||
                        uiState.connectionState == TukaConnectionState.AUTH_ERROR) -> {
                    DrawerErrorHint(
                        title = if (uiState.connectionState == TukaConnectionState.AUTH_ERROR) {
                            "目标鉴权失败"
                        } else {
                            "当前目标暂不可达"
                        },
                        detail = uiState.connectionMessage
                            ?: "请检查目标是否在线，或切换到其他在线 Tuka 实例。",
                        primaryLabel = if (uiState.connectionReconnecting) "重连中…" else "重试连接",
                        primaryEnabled = !uiState.connectionReconnecting,
                        onPrimary = onRetryConnection,
                        secondaryLabel = "切换目标",
                        onSecondary = onOpenTargetManager,
                    )
                }
                uiState.sessions.isEmpty() && !uiState.sidebarError.isNullOrBlank() -> {
                    DrawerErrorHint(
                        title = "会话列表加载失败",
                        detail = uiState.sidebarError,
                        primaryLabel = "重新加载",
                        primaryEnabled = true,
                        onPrimary = onRefresh,
                        secondaryLabel = "切换目标",
                        onSecondary = onOpenTargetManager,
                    )
                }
                uiState.sessions.isEmpty() && uiState.sessionQuery.isEmpty() -> {
                    DrawerEmptyHint(
                        icon = if (uiState.starredOnly) Icons.Filled.StarBorder else Icons.Default.ChatBubbleOutline,
                        title = if (uiState.starredOnly) "还没有收藏的对话" else "还没有对话",
                        detail = if (uiState.starredOnly) {
                            "点会话右侧的星星，就能把它放到这里。"
                        } else {
                            "发送第一条消息后，会话会保存在这里。"
                        },
                    )
                }
                uiState.sessions.isEmpty() -> {
                    DrawerEmptyHint(
                        icon = Icons.Default.Search,
                        title = if (uiState.starredOnly) "收藏里没有匹配的对话" else "没有匹配的对话",
                        detail = "换个关键词试试。",
                    )
                }
                else -> {
                    LazyColumn(
                        state = sessionListState,
                        modifier = Modifier
                            .fillMaxSize()
                            .padding(top = SpacingSm),
                        verticalArrangement = Arrangement.spacedBy(SpacingXs),
                    ) {
                        items(items = filtered, key = { it.id }) { session ->
                            SessionRow(
                                session = session,
                                active = session.id == uiState.activeSessionId,
                                running = uiState.isSessionRunning(session.id),
                                waiting = session.id in uiState.waitingSessionIds,
                                animateSpinner = drawerVisible,
                                onClick = { onSelect(session.id) },
                                onRename = { onRename(session) },
                                onDelete = { onDelete(session) },
                                onToggleStarred = { onToggleStarred(session) },
                            )
                        }
                        if (uiState.sessionsHasMore) {
                            item(key = "load-more-sessions") {
                                LaunchedEffect(filtered.size, uiState.sessionsHasMore) {
                                    onLoadMore()
                                }
                                Box(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .padding(vertical = SpacingSm),
                                    contentAlignment = Alignment.Center,
                                ) {
                                    if (uiState.sessionsLoadingMore) {
                                        LoadingSpinner(
                                            modifier = Modifier.size(20.dp),
                                            strokeWidth = 2.dp,
                                            animating = drawerVisible,
                                        )
                                    } else {
                                        TextButton(onClick = onLoadMore) {
                                            Text("加载更多")
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            PullRefreshIndicator(
                refreshing = uiState.sessionsLoading,
                state = pullRefreshState,
                modifier = Modifier.align(Alignment.TopCenter),
            )
        }

        if (!uiState.sidebarError.isNullOrBlank() && uiState.sessions.isNotEmpty()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(vertical = SpacingSm),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(SpacingXs),
            ) {
                NoticeBanner(
                    text = uiState.sidebarError,
                    tone = BannerTone.Error,
                    modifier = Modifier.weight(1f),
                )
                TextButton(onClick = onRefresh) {
                    Text("重试")
                }
            }
        }
        Spacer(modifier = Modifier.height(SpacingXs))
    }
}

@Composable
private fun DrawerErrorHint(
    title: String,
    detail: String,
    primaryLabel: String,
    primaryEnabled: Boolean,
    onPrimary: () -> Unit,
    secondaryLabel: String? = null,
    onSecondary: (() -> Unit)? = null,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = SpacingSm, vertical = SpacingMd * 2),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(SpacingSm),
    ) {
        Icon(
            imageVector = Icons.Default.WarningAmber,
            contentDescription = null,
            tint = Danger,
            modifier = Modifier.size(32.dp),
        )
        Text(
            text = title,
            style = MaterialTheme.typography.bodyMedium,
            fontWeight = FontWeight.SemiBold,
            color = TextPrimary,
            textAlign = TextAlign.Center,
        )
        Text(
            text = detail,
            style = MaterialTheme.typography.bodySmall,
            color = TextMuted,
            textAlign = TextAlign.Center,
        )
        Row(
            horizontalArrangement = Arrangement.spacedBy(SpacingSm),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Button(
                onClick = onPrimary,
                enabled = primaryEnabled,
                contentPadding = PaddingValues(horizontal = SpacingMd, vertical = 6.dp),
            ) {
                Text(primaryLabel, style = MaterialTheme.typography.labelLarge)
            }
            if (secondaryLabel != null && onSecondary != null) {
                OutlinedButton(
                    onClick = onSecondary,
                    contentPadding = PaddingValues(horizontal = SpacingMd, vertical = 6.dp),
                ) {
                    Text(secondaryLabel, style = MaterialTheme.typography.labelLarge)
                }
            }
        }
    }
}

@Composable
private fun DrawerEmptyHint(
    icon: ImageVector,
    title: String,
    detail: String,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(vertical = SpacingMd * 2),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(SpacingXs),
    ) {
        Icon(icon, contentDescription = null, tint = TextSubtle, modifier = Modifier.size(32.dp))
        Text(title, style = MaterialTheme.typography.bodyMedium, color = TextPrimary)
        Text(detail, style = MaterialTheme.typography.bodySmall, color = TextMuted)
    }
}

@OptIn(ExperimentalComposeUiApi::class)
@Composable
private fun SessionFilterChip(
    label: String,
    selected: Boolean,
    onClick: () -> Unit,
    testTag: String,
    icon: ImageVector? = null,
) {
    Row(
        modifier = Modifier
            .clip(RoundedCornerShape(999.dp))
            .background(if (selected) PrimaryContainer else Color.Transparent)
            .clickable(onClick = onClick)
            .testTag(testTag)
            .semantics { testTagsAsResourceId = true }
            .padding(horizontal = 16.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        if (icon != null) {
            Icon(
                imageVector = icon,
                contentDescription = null,
                tint = if (selected) Primary else TextSubtle,
                modifier = Modifier.size(18.dp),
            )
        }
        Text(
            text = label,
            style = MaterialTheme.typography.labelLarge,
            color = if (selected) Primary else TextSubtle,
            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
        )
    }
}

@OptIn(ExperimentalComposeUiApi::class)
@Composable
private fun SessionRow(
    session: ChatSession,
    active: Boolean,
    running: Boolean,
    waiting: Boolean,
    animateSpinner: Boolean,
    onClick: () -> Unit,
    onRename: () -> Unit,
    onDelete: () -> Unit,
    onToggleStarred: () -> Unit,
) {
    var menuExpanded by remember { mutableStateOf(false) }
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(10.dp))
            .background(if (active) PrimaryContainer.copy(alpha = 0.55f) else Color.Transparent)
            .clickable(onClick = onClick)
            .padding(start = SpacingMd, end = SpacingXs, top = 6.dp, bottom = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (waiting) {
            Text(
                text = "待回复",
                style = MaterialTheme.typography.labelSmall,
                color = Primary,
                modifier = Modifier.testTag("agent.session.waiting.${session.id}"),
            )
        } else if (running) {
            LoadingSpinner(
                modifier = Modifier.size(16.dp).testTag("agent.session.running.${session.id}"),
                color = Primary,
                strokeWidth = 2.dp,
                animating = animateSpinner,
            )
        } else if (session.starred) {
            Icon(
                imageVector = Icons.Filled.Star,
                contentDescription = null,
                tint = Color(0xFFD4A017),
                modifier = Modifier.size(16.dp),
            )
        }
        if (waiting || running || session.starred) {
            Spacer(modifier = Modifier.width(SpacingSm))
        }
        Row(
            modifier = Modifier.weight(1f),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            session.sourceLabel()?.let { label ->
                SessionSourceBadge(label)
            }
            Text(
                text = session.title.ifBlank { EMPTY_SESSION_TITLE },
                style = MaterialTheme.typography.bodyMedium,
                color = if (active) Primary else TextPrimary,
                fontWeight = if (active) FontWeight.SemiBold else FontWeight.Normal,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
        }
        Box {
            IconButton(
                onClick = { menuExpanded = true },
                modifier = Modifier
                    .size(40.dp)
                    .testTag("agent.session.more.${session.id}")
                    .semantics { testTagsAsResourceId = true },
            ) {
                Icon(
                    imageVector = Icons.Default.MoreVert,
                    contentDescription = "更多操作 ${session.title}",
                    tint = TextSubtle,
                    modifier = Modifier.size(20.dp),
                )
            }
            DropdownMenu(
                expanded = menuExpanded,
                onDismissRequest = { menuExpanded = false },
                containerColor = Card,
            ) {
                DropdownMenuItem(
                    text = {
                        Text(
                            text = if (session.starred) "取消收藏" else "收藏",
                            color = TextPrimary,
                        )
                    },
                    leadingIcon = {
                        Icon(
                            imageVector = if (session.starred) Icons.Filled.Star else Icons.Filled.StarBorder,
                            contentDescription = null,
                            tint = if (session.starred) Color(0xFFD4A017) else TextSubtle,
                            modifier = Modifier.size(18.dp),
                        )
                    },
                    onClick = {
                        menuExpanded = false
                        onToggleStarred()
                    },
                    modifier = Modifier
                        .testTag("agent.session.star.${session.id}")
                        .semantics { testTagsAsResourceId = true },
                )
                DropdownMenuItem(
                    text = { Text("重命名", color = TextPrimary) },
                    leadingIcon = {
                        Icon(
                            imageVector = Icons.Default.Edit,
                            contentDescription = null,
                            tint = TextSubtle,
                            modifier = Modifier.size(18.dp),
                        )
                    },
                    onClick = {
                        menuExpanded = false
                        onRename()
                    },
                )
                DropdownMenuItem(
                    text = { Text("删除", color = if (running) TextSubtle else Danger) },
                    leadingIcon = {
                        Icon(
                            imageVector = Icons.Default.Delete,
                            contentDescription = null,
                            tint = if (running) TextSubtle else Danger,
                            modifier = Modifier.size(18.dp),
                        )
                    },
                    enabled = !running,
                    onClick = {
                        menuExpanded = false
                        onDelete()
                    },
                )
            }
        }
    }
}

@Composable
private fun SessionSourceBadge(label: String) {
    Text(
        text = label,
        color = MaterialTheme.colorScheme.onPrimaryContainer,
        style = MaterialTheme.typography.labelSmall,
        fontWeight = FontWeight.Bold,
        maxLines = 1,
        modifier = Modifier
            .clip(RoundedCornerShape(999.dp))
            .background(PrimaryContainer)
            .padding(horizontal = 6.dp, vertical = 2.dp),
    )
}

@OptIn(ExperimentalComposeUiApi::class, ExperimentalFoundationApi::class, ExperimentalMaterial3Api::class)
@Composable
internal fun AgentChatContent(
    uiState: AgentUiState,
    onOpenDrawer: () -> Unit,
    onOpenTargetManager: () -> Unit,
    onRetryConnection: () -> Unit,
    onNewChat: () -> Unit,
    onConsumePendingPrompt: () -> Unit,
    onSend: (String, String?) -> Boolean,
    onStop: () -> Unit,
    codingSession: CodingSessionSource? = null,
    onStopBackgroundTask: (String) -> Unit = {},
    backgroundTaskCount: Int = 0,
    onOpenBackgroundTasks: (() -> Unit)? = null,
    asyncCards: @Composable ((List<ViewerImage>) -> Unit) -> Unit = {},
    onRollback: (AgentEvent, (Result<Unit>) -> Unit) -> Unit,
    onDismissError: () -> Unit,
    onSelectModel: (String) -> Unit,
    onLoadModelCatalog: () -> Unit = {},
    onSelectChatModel: (String) -> Unit = {},
    onSelectThinkingLevel: (String) -> Unit = {},
    onSelectProject: (String) -> Unit,
    onAttachImage: () -> Unit,
    onPasteImages: (List<Uri>) -> Unit,
    onAttachFile: () -> Unit,
    onAttachCamera: () -> Unit,
    onCompact: () -> Unit = {},
    onRemoveImage: (String) -> Unit,
    onRemoveFile: (String) -> Unit,
    onOpenFile: (url: String, name: String, mimeType: String) -> Unit,
    onAnswerQuestion: (List<AgentQuestionAnswer>) -> Unit,
    onDismissQuestion: () -> Unit,
    onBeginQueuedMessageEdit: (String) -> Unit,
    onCancelQueuedMessageEdit: (String) -> Unit,
    onUpdateQueuedMessage: (String, String) -> Unit,
    onDeleteQueuedMessage: (String) -> Unit,
    sideAction: (String, String, String) -> Unit = { _, _, _ -> },
    queueAction: (String, String?) -> Unit = { _, _ -> },
    onSteer: (String, () -> Unit) -> Unit = { _, _ -> },
    memory: ComposerMemory? = null,
) {
    val composer = memory ?: remember(uiState.activeTarget.id) { ComposerMemory() }
    val listState = rememberLazyListState()
    val conversationScrollPositions = composer.scroll
    val isListDragged by listState.interactionSource.collectIsDraggedAsState()
    val markdownRenderer = rememberMarkdownRenderer()
    val keyboardController = LocalSoftwareKeyboardController.current
    val focusManager = LocalFocusManager.current
    val context = LocalContext.current
    val conversationKey = uiState.activeSessionId ?: uiState.sideParent?.let { "side-draft:$it" } ?: DRAFT_SCROLL_KEY
    val draftStates = composer.drafts
    val inputState = draftStates.getOrPut(conversationKey) { androidx.compose.foundation.text.input.TextFieldState() }
    val input = inputState.text
    val composerFocus = remember(inputState) { FocusRequester() }
    val chatScope = rememberCoroutineScope()
    val planModes = composer.plan
    var planMode by planModes.getOrPut(conversationKey) { mutableStateOf(false) }
    LaunchedEffect(uiState.pendingComposerPrompt) {
        val draft = uiState.pendingComposerPrompt ?: return@LaunchedEffect
        inputState.setTextAndPlaceCursorAtEnd(draft.text)
        planMode = draft.mode == "plan"
        onConsumePendingPrompt()
    }
    var rollbackTarget by remember(conversationKey) { mutableStateOf<AgentEvent?>(null) }
    var rollbackBusy by remember { mutableStateOf(false) }
    var rollbackError by remember { mutableStateOf<String?>(null) }
    rollbackTarget?.let { target ->
        AlertDialog(
            onDismissRequest = { if (!rollbackBusy) rollbackTarget = null },
            title = { Text("回滚并编辑这轮问题？") },
            text = { Text(rollbackError ?: "停止当前生成，删除这轮及后续全部对话并清空待发送消息，问题和附件恢复到输入框并替换草稿。已执行的工具操作和已保存的长期记忆不会撤销。") },
            confirmButton = {
                TextButton(enabled = !rollbackBusy, onClick = {
                    rollbackBusy = true
                    onRollback(target) { result ->
                        rollbackBusy = false
                        result.onSuccess {
                            inputState.setTextAndPlaceCursorAtEnd(target.text)
                            planMode = target.mode == "plan" || parseWorkCommand(target.text)?.kind == WorkCommandKind.Plan
                            rollbackTarget = null
                        }
                            .onFailure { rollbackError = it.message ?: "回滚失败" }
                    }
                }) { Text(if (rollbackBusy) "正在停止并回滚…" else "回滚并编辑") }
            },
            dismissButton = { TextButton(enabled = !rollbackBusy, onClick = { rollbackTarget = null }) { Text("取消") } },
        )
    }

    var composerFocused by remember(inputState) { mutableStateOf(false) }
    var followOutput by remember { mutableStateOf(true) }
    var userHasDraggedList by remember { mutableStateOf(false) }
    var restoredConversationKey by remember { mutableStateOf<String?>(null) }
    var editingQueuedMessage by remember(conversationKey) {
        mutableStateOf<QueuedAgentMessage?>(null)
    }
    var queuedMessageDraft by remember(conversationKey) { mutableStateOf("") }
    var viewedImages by remember(conversationKey) {
        mutableStateOf<ImageViewerSelection?>(null)
    }
    var selectedSubagent by remember(conversationKey) {
        mutableStateOf<SelectedSubagentRef?>(null)
    }
    var sideSheetOpen by remember(uiState.activeSessionId, uiState.sideParent) {
        mutableStateOf(false)
    }
    BackHandler(enabled = uiState.sideParent != null) {
        uiState.sideParent?.let { sideAction("back", it, "") }
    }
    val markdownCache = remember(markdownRenderer, conversationKey, uiState.activeTarget.id) {
        ChatMarkdownCache(markdownRenderer, listState)
    }
    DisposableEffect(markdownCache, context.applicationContext) {
        val app = context.applicationContext
        val callbacks = object : android.content.ComponentCallbacks2 {
            override fun onConfigurationChanged(newConfig: android.content.res.Configuration) = Unit
            override fun onLowMemory() = markdownCache.trim()
            override fun onTrimMemory(level: Int) {
                if (level >= android.content.ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN) markdownCache.trim()
            }
        }
        app.registerComponentCallbacks(callbacks)
        onDispose { app.unregisterComponentCallbacks(callbacks) }
    }
    val events = uiState.events
    val partial = events.lastOrNull()?.takeIf { it.partial && !it.isUser }
    // Compare the prefix once per delta, not once for every downstream remember.
    val stableEvents = if (partial == null) events else {
        val prefix = (events as? StreamingEvents)?.history ?: events.subList(0, events.lastIndex)
        remember(prefix) { prefix }
    }
    // Text/thinking deltas cannot affect tool matching unless they shift a tool's
    // part index. Keep absolute positions, invocation and both call/result payloads.
    val tailTools = partial?.parts?.withIndex()?.filter { it.value.isToolCall || it.value.isToolResult }
    val toolExecutions = remember(stableEvents, partial?.invocationId, tailTools,
        uiState.earlyToolResults, uiState.subagentTaskUpdates, uiState.codingProgress, uiState.activeSessionId) {
        buildToolExecutionIndex(events, uiState.earlyToolResults, uiState.subagentTaskUpdates,
            uiState.codingProgress, uiState.activeSessionId)
    }
    val cards = remember(toolExecutions, stableEvents) { workCards(events, toolExecutions) }
    val documents = remember(cards) { cards.associateBy { it.location } }
    val latestPlan = remember(cards) { cards.firstOrNull { it.kind == "implementation_plan" } }
    var readerKey by remember(conversationKey) { mutableStateOf<String?>(null) }
    var focusComposer by remember(inputState) { mutableStateOf(false) }
    val usedAttachmentSlots = uiState.pendingImages.size + uiState.pendingFiles.size + uiState.imageUploadsInProgress
    val reviewEnabled = !uiState.running && !uiState.compacting && usedAttachmentSlots == 0 && uiState.pendingQuestion == null &&
        !uiState.conversationLoading && !uiState.targetOfflineOrAuthError
    val executePlan: (WorkCard) -> Unit = { card ->
        if (reviewEnabled) {
            val note = inputState.text.toString().trim()
            val targetRef = if (card.artifactId.isNotEmpty()) {
                "按实施方案《${card.title}》(v${card.revision}, artifact_id: ${card.artifactId})开始执行。"
            } else {
                "按实施方案《${card.title}》(v${card.revision})开始执行。"
            }
            val text = if (note.isEmpty()) targetRef else "$targetRef\n\n补充说明：$note"
            if (onSend(text, null)) {
                planMode = false
                inputState.clearText()
                readerKey = null
            }
        }
    }
    val executePlanWithCoding: (WorkCard) -> Unit = { card ->
        if (reviewEnabled) {
            val note = inputState.text.toString().trim()
            val targetRef = if (card.artifactId.isNotEmpty()) {
                "/coding 按实施方案《${card.title}》(v${card.revision}, artifact_id: ${card.artifactId})开始执行。"
            } else {
                "/coding 按实施方案《${card.title}》(v${card.revision})开始执行。"
            }
            val text = if (note.isEmpty()) targetRef else "$targetRef\n\n补充说明：$note"
            if (onSend(text, null)) {
                planMode = false
                inputState.clearText()
                readerKey = null
            }
        }
    }
    val revisePlan: (WorkCard) -> Unit = { card ->
        if (card != latestPlan && inputState.text.isBlank()) {
            val prefix = if (card.artifactId.isNotEmpty()) {
                "基于实施方案《${card.title}》(v${card.revision}, artifact_id: ${card.artifactId})修订："
            } else {
                "基于实施方案《${card.title}》(v${card.revision})修订："
            }
            inputState.setTextAndPlaceCursorAtEnd(prefix)
        }
        readerKey = null
        focusComposer = true
    }
    LaunchedEffect(inputState, readerKey, focusComposer) {
        if (readerKey == null && focusComposer) {
            withFrameNanos { }
            composerFocus.requestFocus()
            keyboardController?.show()
            focusComposer = false
        }
    }
    val window = remember(markdownCache) { ChatWindow() }
    val timelineItems = rememberChatRows(events, stableEvents, toolExecutions, uiState.running, window.layouts)
    val saved = conversationScrollPositions[conversationKey]
    val initialEvent = remember(conversationKey, stableEvents, uiState.running) {
        when {
            saved != null && !saved.followOutput -> saved.eventIndex.coerceIn(0, stableEvents.size)
            uiState.running -> stableEvents.size
            else -> lastUserEventIndex(stableEvents) ?: stableEvents.size
        }
    }
    val restored = restoredConversationKey == conversationKey
    IndexVisibleReplies(window, stableEvents, timelineItems, listState, markdownCache, initialEvent, restored)
    val indexing = !window.ready && stableEvents.isNotEmpty()
    // LazyColumn normally preserves the visible key automatically. Don't cancel a
    // fling with requestScrollToItem while prefetch inserts rows above the viewport.
    DisposableEffect(window, window.layouts) {
        if (restoredConversationKey == conversationKey && !followOutput && !listState.isScrollInProgress) {
            val first = listState.firstVisibleItemIndex
            val anchor = listState.layoutInfo.visibleItemsInfo.firstOrNull { it.index == first }?.key
            val newIndex = timelineItems.indexOfFirst { it.key == anchor }
            if (newIndex >= 0 && newIndex != first) {
                listState.requestScrollToItem(newIndex, listState.firstVisibleItemScrollOffset)
            }
        }
        onDispose { }
    }
    val expandedSections = remember(conversationKey) {
        mutableStateMapOf<String, Boolean>()
    }

    LaunchedEffect(uiState.editingQueuedItemId, uiState.queuedMessages) {
        val editing = editingQueuedMessage
        if (editing != null && uiState.queuedMessages.none {
                it.localId == editing.localId && (!editing.sharedItem || it.isEditing)
            }
        ) {
            editingQueuedMessage = null
            queuedMessageDraft = ""
            Toast.makeText(context, "排队消息已变化，编辑已结束", Toast.LENGTH_SHORT).show()
        } else if (editing == null && uiState.editingQueuedItemId != null) {
            val row = uiState.queuedMessages.find { it.localId == uiState.editingQueuedItemId && it.isEditing }
                ?: return@LaunchedEffect
            editingQueuedMessage = row
            queuedMessageDraft = row.text
        }
    }

    // 切走会话时保存其可见位置；再次打开时它比默认锚点拥有更高优先级。
    val sessionRows = key(conversationKey) { rememberUpdatedState(timelineItems) }
    DisposableEffect(conversationKey, listState) {
        onDispose {
            if (restoredConversationKey == conversationKey && listState.layoutInfo.totalItemsCount > 0) {
                val row = sessionRows.value.getOrNull(listState.firstVisibleItemIndex)
                conversationScrollPositions[conversationKey] = ConversationScrollPosition(
                    key = row?.key,
                    eventIndex = row?.eventIndex ?: Int.MAX_VALUE,
                    offset = listState.firstVisibleItemScrollOffset,
                    followOutput = !listState.canScrollForward,
                )
            }
        }
    }

    // 首次打开已完成会话时从最后一个用户问题开始；运行中的会话仍展示最新输出。
    // 若该会话已有滚动快照，则精确恢复快照，不应用默认锚点。
    LaunchedEffect(
        conversationKey,
        uiState.conversationLoading,
        timelineItems.isEmpty(),
        indexing,
        uiState.running,
    ) {
        if (restoredConversationKey != conversationKey) {
            followOutput = false
            userHasDraggedList = false
        }
        if (
            restoredConversationKey == conversationKey ||
            uiState.conversationLoading || indexing ||
            timelineItems.isEmpty()
        ) {
            return@LaunchedEffect
        }

        val savedPosition = conversationScrollPositions[conversationKey]
        if (savedPosition != null) {
            val lastItemIndex = timelineItems.size + if (uiState.running && uiState.events.none { it.partial }) 1 else 0
            followOutput = savedPosition.followOutput
            listState.requestScrollToItem(
                index = if (savedPosition.followOutput) lastItemIndex else {
                    timelineItems.indexOfFirst { it.key == savedPosition.key }.takeIf { it >= 0 }
                        ?: timelineItems.indexOfFirst { it.eventIndex >= savedPosition.eventIndex }.takeIf { it >= 0 }
                        ?: lastItemIndex
                },
                // 偏移是单个 item 内部的像素，不可能接近 Int.MAX_VALUE。历史快照若带上
                // 这个哨兵值，下一次拖动会在 LazyList 测量里溢出成负数并闪退。
                scrollOffset = savedPosition.offset.coerceIn(0, 1_000_000),
            )
        } else if (uiState.running) {
            followOutput = true
            val anchorIndex = timelineItems.size + if (uiState.events.none { it.partial }) 1 else 0
            listState.requestScrollToItem(anchorIndex)
        } else {
            val lastUserIndex = timelineItems
                .indexOfLast { it.item is AgentTimelineItem.UserMessage }
                .takeIf { it >= 0 }
            if (lastUserIndex != null) {
                followOutput = false
                listState.requestScrollToItem(lastUserIndex)
            } else {
                followOutput = true
                listState.requestScrollToItem(timelineItems.size)
            }
        }
        restoredConversationKey = conversationKey
    }

    // 手指开始拖动时立即取消自动跟随,避免滚动动画与手势争抢控制权。
    LaunchedEffect(isListDragged) {
        if (isListDragged) {
            userHasDraggedList = true
            followOutput = false
        }
    }

    // 用户主动滚回底部(包括松手后的 fling)后,恢复后续内容的自动跟随。
    LaunchedEffect(listState) {
        snapshotFlow {
            Triple(isListDragged, listState.isScrollInProgress, listState.canScrollForward)
        }.collect { (dragged, scrolling, canScrollForward) ->
            if (userHasDraggedList && !dragged && !scrolling && !canScrollForward) {
                followOutput = true
            }
        }
    }

    // 把滚动请求并入下一轮列表重测量,避免先按旧高度滚动、再因新高度二次修正。
    // 键覆盖末条事件内容,流式文本增长时也能持续跟随;目标是列表末尾的 1dp 锚点。
    // offset 必须为 0：LazyList 会在同一次测量里回拉不足一屏的内容，从而停在底部。
    // 不能传 Int.MAX_VALUE。该值会原样记进 firstVisibleItemScrollOffset，手指再向上
    // 拖动时 offset - (-delta) 溢出成负数，LazyListMeasure 的 require 直接闪退。
    val showTyping = uiState.running && uiState.events.none { it.partial }
    LaunchedEffect(timelineItems.size, uiState.events.lastOrNull(), followOutput, uiState.conversationLoading, showTyping, restored) {
        if (restored && followOutput && timelineItems.isNotEmpty()) {
            val anchorIndex = timelineItems.size + (if (showTyping) 1 else 0)
            listState.requestScrollToItem(anchorIndex)
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(Background)
            .semantics { testTagsAsResourceId = true }
            .imePadding(),
    ) {
        val activeSideParent = uiState.sideParent
        if (activeSideParent != null) {
            val sideTitle = uiState.sideChatTitle?.ifBlank { null }
                ?: if (uiState.activeSessionId == null) "新侧边会话" else "侧边会话"
            val latestSideReply = remember(uiState.events) {
                uiState.events.asReversed()
                    .firstOrNull { !it.isUser && it.text.isNotBlank() }
                    ?.text
                    ?.trim()
            }
            SideChatTopBar(
                title = sideTitle,
                forkTurnCount = uiState.sideChatForkTurnCount,
                parentTitle = uiState.activeSideParentTitle,
                targetName = uiState.activeTarget.name,
                onBack = { sideAction("back", activeSideParent, "") },
                onInsertToMain = latestSideReply?.let { reply ->
                    {
                        val snippet = "[侧边会话 · $sideTitle]\n$reply\n\n"
                        val parentDraft = composer.drafts.getOrPut(activeSideParent) {
                            androidx.compose.foundation.text.input.TextFieldState()
                        }
                        val existing = parentDraft.text.toString()
                        val merged = if (existing.isBlank()) snippet else "$existing\n\n$snippet"
                        parentDraft.setTextAndPlaceCursorAtEnd(merged)
                        sideAction("back", activeSideParent, "")
                        Toast.makeText(context, "已将侧边会话结论插入主对话输入框", Toast.LENGTH_SHORT).show()
                    }
                },
            )
        } else {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = SpacingXs, vertical = SpacingXs),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            IconButton(onClick = onOpenDrawer) {
                Icon(
                    imageVector = Icons.Default.Menu,
                    contentDescription = "打开会话列表",
                    tint = TextPrimary,
                )
            }
            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(3.dp),
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    val session = uiState.activeSession
                    session?.sourceLabel()?.let { label ->
                        SessionSourceBadge(label)
                    }
                    val title = session?.title?.takeIf { it.isNotBlank() } ?: run {
                        val first = uiState.events.firstOrNull { it.isUser }
                        remember(first) { first?.openingTitle() ?: EMPTY_SESSION_TITLE }
                    }
                    Text(
                        text = title,
                        style = ChatTitleTextStyle,
                        color = TextPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f, fill = false),
                    )
                }
                val dotColor = when {
                    uiState.targets.isEmpty() -> TextSubtle
                    uiState.connectionState == TukaConnectionState.ONLINE -> Success
                    uiState.connectionState == TukaConnectionState.CHECKING || uiState.connectionReconnecting -> Color(0xFFD97706)
                    else -> Danger
                }
                val showHeaderProject = !uiState.projectEditable
                BoxWithConstraints(modifier = Modifier.fillMaxWidth()) {
                    val maxTargetWidth = if (showHeaderProject) maxWidth * 0.56f else maxWidth
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Row(
                            modifier = Modifier
                                .widthIn(max = maxTargetWidth)
                                .clip(RoundedCornerShape(999.dp))
                                .background(CardVariant)
                                .clickable(onClick = onOpenTargetManager)
                                .padding(horizontal = 9.dp, vertical = 3.dp)
                                .testTag("agent.targetSelector"),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(5.dp),
                        ) {
                            Box(
                                modifier = Modifier
                                    .size(8.dp)
                                    .clip(CircleShape)
                                    .background(dotColor),
                            )
                            Text(
                                text = uiState.activeTarget.name,
                                style = ChatHeaderSubtitleTextStyle,
                                color = TextMuted,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.weight(1f, fill = false),
                            )
                            Icon(
                                imageVector = Icons.Default.KeyboardArrowDown,
                                contentDescription = "切换 Tuka 目标",
                                tint = TextSubtle,
                                modifier = Modifier.size(16.dp),
                            )
                        }
                        if (showHeaderProject) {
                            Row(
                                modifier = Modifier
                                    .weight(1f, fill = false)
                                    .testTag("agent.projectBadge"),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                Icon(
                                    imageVector = Icons.Filled.FolderOpen,
                                    contentDescription = null,
                                    tint = TextSubtle,
                                    modifier = Modifier.size(14.dp),
                                )
                                Text(
                                    text = projectDisplayName(
                                        uiState.projects,
                                        uiState.composerProjectId,
                                        uiState.composerProjectFallbackName,
                                    ),
                                    style = ChatHeaderSubtitleTextStyle,
                                    color = TextSubtle,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                    modifier = Modifier.weight(1f, fill = false),
                                )
                            }
                        }
                    }
                }
            }
            if (uiState.canCreateSideChat) {
                SideChatTopBarPill(
                    sides = uiState.sides,
                    onClick = {
                        uiState.activeSessionId?.let { sideAction("list", it, "") }
                        sideSheetOpen = true
                    },
                    modifier = Modifier.padding(start = 6.dp),
                )
            }
            IconButton(onClick = onNewChat) {
                Icon(
                    imageVector = Icons.Default.Add,
                    contentDescription = "新建对话",
                    tint = TextPrimary,
                )
            }
        }
        }

        if (uiState.targets.isEmpty()) {
            Column(
                modifier = Modifier.fillMaxSize().padding(PageHorizontalPadding),
                verticalArrangement = Arrangement.Center,
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                Icon(Icons.Default.AutoAwesome, contentDescription = null, tint = Primary, modifier = Modifier.size(40.dp))
                Spacer(Modifier.height(SpacingSm))
                Text("连接你的 Tuka", style = MaterialTheme.typography.titleLarge, color = TextPrimary)
                Spacer(Modifier.height(SpacingXs))
                Text(
                    "粘贴桌面端的配对链接，或手动填写实例地址和 Token。",
                    style = MaterialTheme.typography.bodySmall,
                    color = TextMuted,
                    textAlign = TextAlign.Center,
                )
                Spacer(Modifier.height(SpacingMd))
                Button(onClick = onOpenTargetManager) { Text("添加连接目标") }
            }
            return@Column
        }

        if (uiState.connectionState == TukaConnectionState.OFFLINE ||
            uiState.connectionState == TukaConnectionState.AUTH_ERROR
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = PageHorizontalPadding, vertical = SpacingXs),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(SpacingXs),
            ) {
                NoticeBanner(
                    text = (uiState.connectionMessage
                        ?: "无法连接到「${uiState.activeTarget.name}」") +
                        if (uiState.connectionState == TukaConnectionState.OFFLINE && !uiState.connectionReconnecting) {
                            "（将自动重试）"
                        } else {
                            ""
                        },
                    tone = BannerTone.Error,
                    modifier = Modifier.weight(1f),
                )
                TextButton(
                    onClick = onRetryConnection,
                    enabled = !uiState.connectionReconnecting,
                ) {
                    Text(if (uiState.connectionReconnecting) "重连中" else "重试")
                }
                TextButton(onClick = onOpenTargetManager) {
                    Text("目标")
                }
            }
        }

        Box(modifier = Modifier.weight(1f)) {
            val showScrollToBottom by remember(uiState.events.isNotEmpty()) {
                derivedStateOf {
                    uiState.events.isNotEmpty() && !followOutput && listState.canScrollForward
                }
            }
            when {
                (uiState.conversationLoading && uiState.events.none { it.local }) || indexing -> {
                    Column(
                        modifier = Modifier
                            .fillMaxSize()
                            .padding(PageHorizontalPadding),
                        verticalArrangement = Arrangement.Center,
                    ) {
                        LoadingState("正在载入对话…")
                    }
                }
                uiState.events.isEmpty() && uiState.sideParent != null -> {
                    SideChatEmptyState(
                        parentTitle = uiState.activeSideParentTitle,
                    )
                }
                uiState.events.isEmpty() -> {
                    AgentEmptyState(
                        projects = uiState.projects,
                        selectedProjectId = uiState.composerProjectId,
                        selectedProjectFallbackName = uiState.composerProjectFallbackName,
                        projectEditable = uiState.projectEditable,
                        targetOffline = uiState.targetOfflineOrAuthError,
                        onSelectProject = onSelectProject,
                    )
                }
                else -> {
                    val conversationImageGallery = remember(stableEvents) {
                        val images = mutableListOf<ViewerImage>()
                        val offsets = mutableMapOf<String, Int>()
                        stableEvents.forEach { event ->
                            offsets[event.stableId] = images.size
                            if (event.isUser) {
                                images += event.parts.filter { it.isImage }.mapNotNull { part ->
                                    part.url?.let { url ->
                                        ViewerImage(url, part.name ?: "上传的图片")
                                    }
                                }
                            }
                        }
                        ConversationImageGallery(images, offsets)
                    }
                    val currentToolExecutions by rememberUpdatedState(toolExecutions)
                    val openSubagentByTaskId = remember {
                        { targetTaskId: String ->
                            val matched = currentToolExecutions.byCallLocation.values.firstOrNull { exec ->
                                val toolName = exec.call?.name ?: exec.result?.name
                                if (!isSubagentToolName(toolName)) return@firstOrNull false
                                val resObj = exec.result?.result as? kotlinx.serialization.json.JsonObject
                                val tid = (resObj?.get("task_id") as? kotlinx.serialization.json.JsonPrimitive)?.contentOrNull
                                tid == targetTaskId
                            }
                            if (matched != null) {
                                selectedSubagent = SelectedSubagentRef(
                                    invocationId = matched.invocationId,
                                    callId = matched.call?.callId ?: matched.result?.callId,
                                    callLocation = matched.callLocation,
                                    resultLocation = matched.resultLocation,
                                    fallbackExecution = matched,
                                )
                            }
                        }
                    }
                    androidx.compose.runtime.CompositionLocalProvider(
                        LocalOpenSubagentByTaskId provides openSubagentByTaskId,
                    ) {
                    LazyColumn(
                        state = listState,
                        modifier = Modifier.fillMaxSize().testTag("agent.timeline"),
                        contentPadding = PaddingValues(
                            horizontal = PageHorizontalPadding,
                            vertical = SpacingMd,
                        ),
                        verticalArrangement = Arrangement.spacedBy(0.dp),
                    ) {
                        itemsIndexed(
                            items = timelineItems,
                            key = { _, row -> row.key },
                            contentType = { _, row -> row.item.javaClass },
                        ) { itemIndex, row ->
                            val item = row.item
                            val topPadding = when {
                                row.insideTable -> 0.dp
                                row.continuation -> MARKDOWN_BLOCK_SPACING
                                itemIndex == 0 -> 0.dp
                                item is AgentTimelineItem.UserMessage -> SpacingLg
                                item is AgentTimelineItem.ActivityGroup -> if (item.isFirstInAssistantTurn) SpacingMd else 6.dp
                                item is AgentTimelineItem.ThinkingGroup -> if (item.isFirstInAssistantTurn) SpacingMd else 6.dp
                                item is AgentTimelineItem.AssistantMessage -> if (item.isFirstInAssistantTurn) SpacingMd else 6.dp
                                item is AgentTimelineItem.Compaction -> SpacingSm
                                else -> SpacingSm
                            }
                            Box(modifier = Modifier.fillMaxWidth().padding(top = topPadding)) {
                                when (item) {
                                    is AgentTimelineItem.UserMessage -> {
                                        val event = item.event
                                        UserEventMessage(
                                            event = event,
                                            eventIndex = item.eventIndex,
                                            activeTarget = uiState.activeTarget,
                                            sessionId = uiState.activeSessionId,
                                            onRollback = if (!rollbackBusy && !uiState.compacting && !event.local && event.id != null) {
                                                { rollbackError = null; rollbackTarget = event }
                                            } else {
                                                null
                                            },
                                            onImageOpen = { eventImages, initialIndex ->
                                                val offset = conversationImageGallery.offsets[event.stableId]
                                                viewedImages = if (offset == null) {
                                                    ImageViewerSelection(eventImages, initialIndex)
                                                } else {
                                                    ImageViewerSelection(
                                                        conversationImageGallery.images,
                                                        offset + initialIndex,
                                                    )
                                                }
                                            },
                                            onFileOpen = onOpenFile,
                                        )
                                    }
                                    is AgentTimelineItem.ActivityGroup -> {
                                        val inline = item.steps.mapNotNull { step ->
                                            (step as? ActivityStep.ToolCall)?.execution?.callLocation
                                                ?.let(documents::get)
                                                ?.takeIf { it.kind != "todos" }
                                        }
                                        val regular = item.steps.filter { step ->
                                            val execution = (step as? ActivityStep.ToolCall)?.execution
                                            execution == null || (execution.callLocation?.let(documents::get) == null &&
                                                !isSuccessfulTodosExecution(execution))
                                        }
                                        @Composable
                                        fun TodoCards() {
                                            item.todos.forEach { card ->
                                                val section = "todos:${item.key}:${card.workId}"
                                                key(section) {
                                                    val expanded = expandedSections[section] != false
                                                    WorkDocument(card, expanded) {
                                                        expandedSections[section] = !expanded
                                                    }
                                                }
                                            }
                                        }
                                        val nestedTodos = !item.isLastActivity && item.todos.isNotEmpty()
                                        val showGroup = regular.isNotEmpty() || nestedTodos
                                        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                                            if (showGroup) ActivityGroupItem(
                                                nestedTodos = if (nestedTodos) ({ TodoCards() }) else null,
                                                item = if (regular.size == item.steps.size) item else item.copy(steps = regular),
                                                sessionId = uiState.activeSessionId,
                                                subagentSteps = uiState.subagentSteps,
                                                sessionRunning = uiState.running,
                                                selectedSubagent = selectedSubagent,
                                                expandedSections = expandedSections,
                                                onOpenSubagent = { execution ->
                                                    selectedSubagent = SelectedSubagentRef(
                                                        invocationId = execution.invocationId,
                                                        callId = execution.call?.callId ?: execution.result?.callId,
                                                        callLocation = execution.callLocation,
                                                        resultLocation = execution.resultLocation,
                                                        fallbackExecution = execution,
                                                    )
                                                },
                                            )
                                            inline.forEach { card ->
                                                key(card.key) {
                                                    WorkDocument(card, expanded = true) {
                                                        readerKey = card.key
                                                    }
                                                }
                                            }
                                            if (item.isLastActivity) TodoCards()
                                            if (!showGroup) {
                                                item.trailingUsage?.let { AssistantMessageTools(copyableText = "", usage = it) }
                                            }
                                        }
                                    }
                                    is AgentTimelineItem.ThinkingGroup -> {
                                        ThinkingGroupItem(
                                            item = item,
                                            sessionRunning = uiState.running,
                                            expanded = expandedSections[item.key] == true,
                                            onToggle = {
                                                expandedSections[item.key] = !(expandedSections[item.key] == true)
                                            },
                                        )
                                    }
                                    is AgentTimelineItem.AssistantMessage -> {
                                        AssistantMessageItem(
                                            item = item,
                                            activeTarget = uiState.activeTarget,
                                            sessionId = uiState.activeSessionId,
                                            markdownRenderer = markdownRenderer,
                                            cache = markdownCache,
                                            row = row,
                                            imageDimensions = uiState.imageDimensions,
                                            onAnswerImageOpen = { image ->
                                                viewedImages = ImageViewerSelection(listOf(image), 0)
                                            },
                                            onFileOpen = onOpenFile,
                                        )
                                    }
                                    is AgentTimelineItem.Compaction -> {
                                        CompactionStatusItem(
                                            item = item,
                                            sessionRunning = uiState.running,
                                            expanded = expandedSections[item.key] == true,
                                            onToggle = {
                                                expandedSections[item.key] = !(expandedSections[item.key] == true)
                                            },
                                        )
                                    }
                                }
                            }
                        }
                        if (showTyping) {
                            item(key = "agent-typing") {
                                Box(modifier = Modifier.padding(top = SpacingSm)) {
                                    TypingIndicator()
                                }
                            }
                        }
                        item(key = BOTTOM_ANCHOR_KEY) {
                            Spacer(modifier = Modifier.height(1.dp))
                        }
                    }
                    }
                }
            }

            if (showScrollToBottom) {
                SmallFloatingActionButton(
                    onClick = {
                        followOutput = true
                        val anchorIndex = timelineItems.size + (if (showTyping) 1 else 0)
                        chatScope.launch {
                            listState.animateScrollToItem(anchorIndex)
                        }
                    },
                    shape = CircleShape,
                    containerColor = Card,
                    contentColor = TextPrimary,
                    modifier = Modifier
                        .align(Alignment.BottomEnd)
                        .padding(SpacingMd)
                        .border(1.dp, Border, CircleShape)
                        .testTag("agent.scrollToBottom"),
                ) {
                    Icon(
                        imageVector = Icons.Default.KeyboardArrowDown,
                        contentDescription = "回到底部",
                    )
                }
            }
        }

        if (!uiState.streamError.isNullOrBlank()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = PageHorizontalPadding),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                NoticeBanner(
                    text = uiState.streamError,
                    tone = if (uiState.streamError == "已停止本次回答。") BannerTone.Info else BannerTone.Error,
                    modifier = Modifier.weight(1f),
                )
                IconButton(onClick = onDismissError) {
                    Icon(
                        Icons.Default.Close,
                        contentDescription = "关闭提示",
                        tint = TextSubtle,
                        modifier = Modifier.size(18.dp),
                    )
                }
            }
        }

        val modelEditable = uiState.modelEditable

        if (!uiState.modelSettingsError.isNullOrBlank() && modelEditable) {
            Text(
                text = uiState.modelSettingsError,
                style = MaterialTheme.typography.labelSmall,
                color = Danger,
                modifier = Modifier.padding(horizontal = PageHorizontalPadding),
            )
        }

        if (uiState.pendingImages.isNotEmpty()) {
            Column {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState())
                        .padding(horizontal = PageHorizontalPadding, vertical = SpacingXs),
                    horizontalArrangement = Arrangement.spacedBy(SpacingSm),
                ) {
                    uiState.pendingImages.forEachIndexed { imageIndex, image ->
                        PendingImagePreview(
                            image = image,
                            activeTarget = uiState.activeTarget,
                            sessionId = uiState.activeSessionId,
                            onOpen = {
                                viewedImages = ImageViewerSelection(
                                    images = uiState.pendingImages.map { pendingImage ->
                                        ViewerImage(pendingImage.url, pendingImage.name)
                                    },
                                    initialIndex = imageIndex,
                                )
                            },
                            onRemove = { onRemoveImage(image.localId) },
                        )
                    }
                }
            }
        }
		if (uiState.pendingFiles.isNotEmpty()) {
			Row(
				modifier = Modifier
					.fillMaxWidth()
					.horizontalScroll(rememberScrollState())
					.padding(horizontal = PageHorizontalPadding, vertical = SpacingXs),
				horizontalArrangement = Arrangement.spacedBy(SpacingSm),
			) {
				uiState.pendingFiles.forEach { file ->
					PendingFilePreview(file = file, onRemove = { onRemoveFile(file.localId) })
				}
			}
		}
		if (uiState.imageUploadsInProgress > 0) {
			Row(
				modifier = Modifier.padding(horizontal = PageHorizontalPadding, vertical = SpacingXs),
				verticalAlignment = Alignment.CenterVertically,
				horizontalArrangement = Arrangement.spacedBy(SpacingSm),
			) {
				LoadingSpinner(modifier = Modifier.size(16.dp), strokeWidth = 2.dp)
				Text("附件上传中，完成后即可发送", style = MaterialTheme.typography.labelSmall, color = TextSubtle)
			}
		}
		uiState.imageUploadError?.let { error ->
			Text(error, style = MaterialTheme.typography.labelSmall, color = Danger, modifier = Modifier.padding(horizontal = PageHorizontalPadding))
		}
        if (uiState.runSnapshot != null || uiState.uncreatedSessions.isNotEmpty()) {
            SessionControls(uiState, sideAction, queueAction, showSideNavigation = false, onDismissError = onDismissError)
        }
        if (uiState.queuedMessages.isNotEmpty()) {
            QueuedMessagesPanel(
                uiState = uiState,
                queueAction = queueAction,
                onEdit = { queuedMessage ->
                    onBeginQueuedMessageEdit(queuedMessage.localId)
                    if (!queuedMessage.sharedItem) {
                        editingQueuedMessage = queuedMessage
                        queuedMessageDraft = queuedMessage.text
                    }
                },
                onDelete = onDeleteQueuedMessage,
            )
        }
        asyncCards { images -> viewedImages = ImageViewerSelection(images, 0) }
        uiState.pendingQuestion?.let { question ->
            AskUserPanel(
                question = question,
                submitting = uiState.answeringQuestion,
                error = uiState.questionError,
                onSubmit = onAnswerQuestion,
                onDismiss = onDismissQuestion,
            )
        }
        val canSend = (input.isNotBlank() || uiState.pendingImages.isNotEmpty() || uiState.pendingFiles.isNotEmpty()) &&
            !uiState.conversationLoading && !uiState.isSubmitting && !uiState.steering &&
            uiState.imageUploadsInProgress == 0 &&
            !uiState.targetOfflineOrAuthError
        val attachEnabled = usedAttachmentSlots < MAX_AGENT_ATTACHMENTS &&
            !uiState.conversationLoading &&
            !uiState.targetOfflineOrAuthError
        val selectedWork = cards.firstOrNull { it.key == readerKey }
        if (selectedWork != null) key(selectedWork.key) {
            WorkReader(
                card = selectedWork,
                enabled = reviewEnabled && !rollbackBusy,
                draft = input.toString().trim(),
                close = { readerKey = null },
                execute = { executePlan(selectedWork) },
                executeWithCoding = { executePlanWithCoding(selectedWork) },
                revise = { revisePlan(selectedWork) },
            ) {
                MarkdownText(selectedWork.markdown, markdownRenderer, uiState.activeTarget, uiState.activeSessionId)
            }
        }
        val composerBorderColor = if (composerFocused) Primary.copy(alpha = 0.72f) else Border
        val composerShadowColor = if (composerFocused) Primary.copy(alpha = 0.22f) else Color.Black.copy(alpha = 0.14f)
        val sendBrush = if (canSend) {
            Brush.linearGradient(listOf(Primary, PrimaryPressed))
        } else {
            SolidColor(CardVariant)
        }
        val supportsImages = uiState.supportsImages(uiState.selectedModel)
        val supportsFiles = uiState.supportsFiles(uiState.selectedModel)
        val density = LocalDensity.current
        val imeVisible = WindowInsets.ime.getBottom(density) > 0
        val composerExpanded = imeVisible || input.isNotEmpty()
        val adaptiveComposerShape = RoundedCornerShape(if (composerExpanded) 22.dp else 24.dp)
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 10.dp, vertical = SpacingSm),
        ) {
        ComposerLayout(
            expanded = composerExpanded,
            modifier = Modifier
                .fillMaxWidth()
                .animateContentSize(animationSpec = spring(stiffness = Spring.StiffnessMediumLow))
                .shadow(
                    elevation = if (composerFocused) 6.dp else 4.dp,
                    shape = adaptiveComposerShape,
                    clip = false,
                    ambientColor = composerShadowColor,
                    spotColor = composerShadowColor,
                )
                .clip(adaptiveComposerShape)
                .background(Card)
                .border(
                    width = 1.dp,
                    color = composerBorderColor,
                    shape = adaptiveComposerShape,
                )
                .padding(
                    start = if (composerExpanded) 8.dp else 6.dp,
                    end = if (composerExpanded) 8.dp else 6.dp,
                    top = if (composerExpanded) 8.dp else 6.dp,
                    bottom = 6.dp,
                ),
            attach = {
                key(uiState.activeTarget.id, conversationKey) {
                    val compactEnabled = !uiState.activeSessionId.isNullOrBlank() &&
                        !uiState.conversationLoading &&
                        !uiState.running &&
                        !uiState.compacting &&
                        !rollbackBusy &&
                        uiState.pendingQuestion == null &&
                        !uiState.targetOfflineOrAuthError &&
                        uiState.capabilities?.features?.manualCompaction == true &&
                        (uiState.canCompact ?: remember(uiState.events) { hasCompactableHistory(uiState.events) })
                    ComposerMenu(
                        showImages = supportsImages,
                        showFiles = supportsFiles,
                        attachEnabled = attachEnabled,
                        plan = planMode,
                        planEnabled = !uiState.conversationLoading && !rollbackBusy,
                        compactEnabled = compactEnabled,
                        showBackgroundTasks = uiState.activeSessionId != null &&
                            uiState.capabilities?.features?.asyncTasksV1 == true &&
                            onOpenBackgroundTasks != null,
                        backgroundTaskCount = backgroundTaskCount,
                        onCamera = onAttachCamera,
                        onPhotos = onAttachImage,
                        onFiles = onAttachFile,
                        onTogglePlan = {
                            planMode = !planMode
                            focusComposer = true
                        },
                        onCompact = onCompact,
                        onOpenBackgroundTasks = { onOpenBackgroundTasks?.invoke() },
                    )
                }
            },
            input = {
                // A sheet can own window focus during navigation. Reusing the editor then
                // leaves the IME connected to the previous draft even after the sheet closes.
                key(inputState) {
                    BasicTextField(
                        state = inputState,
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(min = 32.dp, max = 160.dp)
                            .padding(vertical = 2.dp)
                            .focusRequester(composerFocus)
                            .onFocusChanged { composerFocused = it.isFocused }
                            .contentReceiver { content ->
                                receivePastedImages(
                                    content = content,
                                    context = context,
                                    supportsImages = supportsImages,
                                    remainingSlots = MAX_AGENT_ATTACHMENTS - usedAttachmentSlots,
                                    onImages = onPasteImages,
                                )
                            }
                            .testTag("agent.input"),
                        lineLimits = TextFieldLineLimits.MultiLine(maxHeightInLines = 6),
                        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Default),
                        enabled = !uiState.conversationLoading,
                        textStyle = ChatBodyTextStyle.copy(
                            color = TextPrimary,
                            fontSize = 14.sp,
                            lineHeight = 20.sp,
                        ),
                        cursorBrush = SolidColor(Primary),
                        decorator = { innerTextField ->
                            Box(contentAlignment = Alignment.CenterStart) {
                                if (input.isEmpty()) {
                                    Text(
                                        text = when {
                                            uiState.runSnapshot?.active?.phase == "stopping" -> "正在停止…"
                                            uiState.isSubmitting -> "正在提交…"
                                            planMode -> "Plan 模式：描述需求或修改意见，仅调研并编写方案…"
                                            uiState.sideParent != null && uiState.activeSessionId != null -> "继续在侧边会话提问…"
                                            uiState.sideParent != null -> "基于当前主会话上下文提问…"
                                            supportsFiles -> "输入消息，或添加附件"
                                            supportsImages -> "输入消息，或添加图片"
                                            else -> "输入消息"
                                        },
                                        style = ChatBodyTextStyle.copy(fontSize = 14.sp, lineHeight = 20.sp),
                                        color = TextSubtle,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                                innerTextField()
                            }
                        },
                    )
                }
            },
            model = {
                AgentModelSelector(
                    selectedModel = uiState.selectedModel,
                    models = uiState.availableModels,
                    modelNames = uiState.modelInfos.filter { it.displayName.isNotBlank() }.associate { it.name to it.displayName },
                    initialized = uiState.modelSettingsInitialized,
                    enabled = uiState.chatModelSelectorEnabled,
                    compact = !composerExpanded,
                    locked = !modelEditable,
                    effectiveChatModel = uiState.effectiveChatModel,
                    followsSettings = uiState.sessionChatModel == null,
                    defaultChatModel = uiState.defaultChatModels[uiState.selectedModel],
                    modelCatalog = uiState.modelCatalog,
                    catalogLoading = uiState.modelCatalogLoading,
                    catalogError = uiState.modelCatalogError,
                    onLoadCatalog = onLoadModelCatalog,
                    onSelectModel = onSelectModel,
                    onSelectChatModel = onSelectChatModel,
                    onSelectThinkingLevel = onSelectThinkingLevel,
                )
            },
            actions = {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    if ((uiState.canSteer || uiState.steering) && !planMode &&
                        validSteerText(input.toString(), uiState.hasSteerAttachments)
                    ) {
                        TextButton(
                            enabled = canSend && !uiState.steering,
                            modifier = Modifier.testTag("agent.steer"),
                            onClick = {
                                val message = inputState.text.toString()
                                onSteer(message) {
                                    if (inputState.text.toString() == message) inputState.clearText()
                                    followOutput = true
                                }
                            },
                        ) { Text(if (uiState.steering) "引导中…" else "实时引导", style = MaterialTheme.typography.labelMedium) }
                    }
                    if (uiState.running || uiState.pendingQuestion != null || uiState.isSubmitting) {
                        val stopping = uiState.runSnapshot?.active?.phase == "stopping" && uiState.pendingQuestion == null
                        Box(
                            contentAlignment = Alignment.Center,
                            modifier = Modifier
                                .size(32.dp)
                                .shadow(
                                    elevation = 4.dp,
                                    shape = CircleShape,
                                    ambientColor = Color.Black.copy(alpha = 0.2f),
                                    spotColor = Color.Black.copy(alpha = 0.2f),
                                )
                                .clip(CircleShape)
                                .background(TextPrimary)
                                .semantics {
                                    contentDescription = when {
                                        stopping -> "正在停止"
                                        uiState.pendingQuestion != null -> "取消提问"
                                        uiState.isSubmitting && !uiState.running -> "取消提交"
                                        else -> "停止生成"
                                    }
                                }
                                .clickable(enabled = !stopping, onClick = onStop),
                        ) {
                            if (stopping) LoadingSpinner(modifier = Modifier.size(16.dp), color = Card, strokeWidth = 2.dp)
                            else Box(
                                modifier = Modifier
                                    .size(13.dp)
                                    .border(2.dp, Card, RoundedCornerShape(3.dp)),
                            )
                        }
                    }
                    Box(
                        contentAlignment = Alignment.Center,
                        modifier = Modifier
                            .size(32.dp)
                            .shadow(
                                elevation = if (canSend) 4.dp else 0.dp,
                                shape = CircleShape,
                                ambientColor = Primary.copy(alpha = 0.28f),
                                spotColor = Primary.copy(alpha = 0.28f),
                            )
                            .clip(CircleShape)
                            .background(brush = sendBrush, shape = CircleShape)
                            .testTag("agent.send")
                            .clickable(enabled = canSend) {
                                followOutput = true
                                val message = inputState.text.toString()
                                val plan = planMode && parseWorkCommand(message)?.kind != WorkCommandKind.Coding
                                if (onSend(message, if (plan) "plan" else null)) {
                                    planMode = false
                                    inputState.clearText()
                                    // 发送后收起键盘,避免遮挡刚到达的回复。
                                    keyboardController?.hide()
                                    focusManager.clearFocus()
                                }
                            },
                    ) {
                        Icon(
                            imageVector = Icons.Default.ArrowUpward,
                            contentDescription = "发送",
                            tint = if (canSend) MaterialTheme.colorScheme.onPrimary else TextSubtle,
                            modifier = Modifier.size(16.dp),
                        )
                    }
                }
            },
        )
        }
        }

    uiState.conflictingEdit?.let { draft ->
        AlertDialog(
            onDismissRequest = {},
            title = { Text("队列编辑未确认") },
            text = { Text("远端状态可能已变化。可将修改追加到当前草稿，不会自动发送。\n$draft", maxLines = 8) },
            confirmButton = {
                TextButton({
                    inputState.setTextAndPlaceCursorAtEnd(listOf(inputState.text.toString(), draft).filter { it.isNotEmpty() }.joinToString("\n"))
                    queueAction("dismiss_conflict", null)
                }) { Text("另存草稿") }
            },
            dismissButton = {
                TextButton({ queueAction("dismiss_conflict", null) }) { Text("重新加载远端版本") }
            },
        )
    }
    editingQueuedMessage?.let { queuedMessage ->
        val canSave = queuedMessageDraft.isNotBlank() ||
            (!queuedMessage.sharedItem && (queuedMessage.images.isNotEmpty() || queuedMessage.files.isNotEmpty()))
        AlertDialog(
            onDismissRequest = {
                onCancelQueuedMessageEdit(queuedMessage.localId)
                editingQueuedMessage = null
                queuedMessageDraft = ""
            },
            title = { Text("修改排队消息") },
            text = {
                OutlinedTextField(
                    value = queuedMessageDraft,
                    onValueChange = { queuedMessageDraft = it },
                    label = { Text("消息内容") },
                    minLines = 2,
                    maxLines = 5,
                    modifier = Modifier.fillMaxWidth(),
                )
            },
            confirmButton = {
                TextButton(
                    enabled = canSave,
                    onClick = {
                        onUpdateQueuedMessage(queuedMessage.localId, queuedMessageDraft)
                        editingQueuedMessage = null
                        queuedMessageDraft = ""
                    },
                ) {
                    Text("保存")
                }
            },
            dismissButton = {
                TextButton(
                    onClick = {
                        onCancelQueuedMessageEdit(queuedMessage.localId)
                        editingQueuedMessage = null
                        queuedMessageDraft = ""
                    },
                ) {
                    Text("取消")
                }
            },
        )
    }

    val activeSubagentExecution = selectedSubagent?.let { ref ->
        resolveSelectedSubagentExecution(ref, uiState.events, toolExecutions)
    }
    if (activeSubagentExecution != null) {
        val activeSubagentLiveSteps = remember(
            activeSubagentExecution,
            uiState.activeSessionId,
            uiState.subagentSteps,
        ) {
            val sid = uiState.activeSessionId.orEmpty()
            val inv = activeSubagentExecution.invocationId.orEmpty()
            val cid = (activeSubagentExecution.call?.callId ?: activeSubagentExecution.result?.callId).orEmpty()
            if (sid.isNotBlank() && inv.isNotBlank() && cid.isNotBlank()) {
                uiState.subagentSteps[SubagentProgressKey(sid, inv, cid)]
            } else {
                null
            }
        }
        SubagentDetailFullScreen(
            codingSession = codingSession,
            onOpenFile = onOpenFile,
            execution = activeSubagentExecution,
            liveSteps = activeSubagentLiveSteps,
            sessionRunning = uiState.running,
            activeTarget = uiState.activeTarget,
            sessionId = uiState.activeSessionId,
            markdownRenderer = markdownRenderer,
            imageDimensions = uiState.imageDimensions,
            onDismiss = { selectedSubagent = null },
            onOpenGallery = { images, initialIndex ->
                viewedImages = ImageViewerSelection(images, initialIndex)
            },
            onStopBackgroundTask = onStopBackgroundTask,
        )
    }

    val sideSheetParentId = uiState.activeSessionId
    if (sideSheetOpen && sideSheetParentId != null && uiState.sideParent == null) {
        SideChatListSheet(
            parentSessionId = sideSheetParentId,
            sides = uiState.sides,
            loading = uiState.sidesLoading,
            onDismiss = { sideSheetOpen = false },
            onSideAction = sideAction,
        )
    }

    viewedImages?.let { selection ->
        FullscreenImageViewer(
            images = selection.images,
            initialIndex = selection.initialIndex,
            activeTarget = uiState.activeTarget,
            sessionId = uiState.activeSessionId,
            imageDimensions = uiState.imageDimensions,
            onDismiss = { viewedImages = null },
        )
    }
}

@Composable
private fun QueuedMessagesPanel(
    uiState: AgentUiState,
    queueAction: (String, String?) -> Unit,
    onEdit: (QueuedAgentMessage) -> Unit,
    onDelete: (String) -> Unit,
) {
    val queuedMessages = uiState.queuedMessages
    val shared = uiState.capabilities?.features?.sessionRunsV1 == true
    val snapshot = uiState.runSnapshot
    val rows = remember(snapshot) {
        snapshot?.queue.orEmpty().associateBy { it.itemId }
    }
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(horizontal = PageHorizontalPadding, vertical = SpacingXs)
            .clip(RoundedCornerShape(10.dp))
            .background(PrimaryContainer.copy(alpha = 0.42f))
            .border(1.dp, Primary.copy(alpha = 0.22f), RoundedCornerShape(10.dp))
            .padding(horizontal = SpacingSm, vertical = SpacingXs),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(
                text = "已排队 ${queuedMessages.size} 条",
                style = MaterialTheme.typography.labelSmall,
                color = Primary,
            )
            Text(
                text = when {
                    queuedMessages.any { it.importOperation != null } -> "旧版本地待发需逐条导入"
                    shared -> "由当前目标管理"
                    else -> "当前回答完成后依次发送"
                },
                style = MaterialTheme.typography.labelSmall,
                color = TextSubtle,
            )
        }
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(max = 176.dp)
                .verticalScroll(rememberScrollState()),
        ) {
            queuedMessages.forEachIndexed { index, queuedMessage ->
                val item = rows[queuedMessage.localId]
                val actions = remember(snapshot, item, uiState.pendingEditId) {
                    if (item != null && snapshot != null && uiState.pendingEditId != item.itemId) snapshot.queueActions(item)
                    else emptySet()
                }
                val attachmentCount = queuedMessage.images.size + queuedMessage.files.size
                Row(
                    modifier = Modifier.testTag("agent.queue.${queuedMessage.localId}.row")
                        .fillMaxWidth()
                        .padding(top = SpacingXs),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(SpacingXs),
                ) {
                    Box(
                        modifier = Modifier
                            .size(22.dp)
                            .clip(CircleShape)
                            .background(Primary.copy(alpha = 0.12f)),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            text = "${index + 1}",
                            style = MaterialTheme.typography.labelSmall,
                            color = Primary,
                        )
                    }
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = item?.preview ?: queuedMessage.text.ifBlank { "仅发送附件" },
                            style = MaterialTheme.typography.bodySmall,
                            color = TextPrimary,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                        )
                        if (item != null) {
                            Text(
                                text = listOf(formatQueueOrigin(item.origin), formatQueueState(item.state), formatQueueErrorCode(item.errorCode))
                                    .filter { it.isNotBlank() }.joinToString(" · "),
                                style = MaterialTheme.typography.labelSmall,
                                color = if (item.errorCode.isBlank()) TextMuted else Danger,
                            )
                            QueueItemActions(item, actions, queueAction)
                        }
                        if (attachmentCount > 0) {
                            Text(
                                text = "$attachmentCount 个附件",
                                style = MaterialTheme.typography.labelSmall,
                                color = TextSubtle,
                            )
                        }
                    }
                    if (shared && !queuedMessage.sharedItem) {
                        TextButton(
                            onClick = { queueAction("import", queuedMessage.localId) },
                            enabled = queuedMessage.importOperation != null,
                            modifier = Modifier.testTag("agent.queue.${queuedMessage.localId}.import"),
                        ) { Text("导入并排队") }
                    } else if (uiState.pendingEditId == queuedMessage.localId) {
                        LoadingSpinner(modifier = Modifier.size(18.dp), strokeWidth = 2.dp)
                    } else if (!queuedMessage.sharedItem || "edit" in actions) IconButton(
                        onClick = { onEdit(queuedMessage) },
                        enabled = !queuedMessage.isEditing && uiState.pendingEditId == null,
                        modifier = Modifier.testTag("agent.queue.${queuedMessage.localId}.edit").size(30.dp),
                    ) {
                        Icon(
                            Icons.Default.Edit,
                            contentDescription = "修改第 ${index + 1} 条排队消息",
                            tint = Primary,
                            modifier = Modifier.size(16.dp),
                        )
                    }
                    if (!queuedMessage.sharedItem || "remove" in actions) IconButton(
                        onClick = { onDelete(queuedMessage.localId) },
                        enabled = !queuedMessage.isEditing,
                        modifier = Modifier.testTag("agent.queue.${queuedMessage.localId}.remove").size(30.dp),
                    ) {
                        Icon(
                            Icons.Default.Delete,
                            contentDescription = "删除第 ${index + 1} 条排队消息",
                            tint = Danger,
                            modifier = Modifier.size(16.dp),
                        )
                    }
                }
            }
        }
    }
}


private object AboveComposer : PopupPositionProvider {
    override fun calculatePosition(
        anchorBounds: IntRect,
        windowSize: IntSize,
        layoutDirection: LayoutDirection,
        popupContentSize: IntSize,
    ) = IntOffset(
        anchorBounds.left.coerceIn(0, (windowSize.width - popupContentSize.width).coerceAtLeast(0)),
        (anchorBounds.top - popupContentSize.height).coerceAtLeast(0),
    )
}

@Composable
private fun ComposerMenu(
    showImages: Boolean,
    showFiles: Boolean,
    attachEnabled: Boolean,
    plan: Boolean,
    planEnabled: Boolean,
    compactEnabled: Boolean,
    showBackgroundTasks: Boolean = false,
    backgroundTaskCount: Int = 0,
    onCamera: () -> Unit,
    onPhotos: () -> Unit,
    onFiles: () -> Unit,
    onTogglePlan: () -> Unit,
    onCompact: () -> Unit,
    onOpenBackgroundTasks: () -> Unit = {},
) {
    var expanded by remember { mutableStateOf(false) }
    val keyboard = LocalSoftwareKeyboardController.current
    val focus = LocalFocusManager.current
    Box {
        Box(
            contentAlignment = Alignment.Center,
            modifier = Modifier.size(40.dp).clip(CircleShape).background(CardVariant)
                .testTag("agent.attach").clickable {
                    keyboard?.hide()
                    focus.clearFocus()
                    expanded = !expanded
                },
        ) {
            Icon(Icons.Default.Add, "添加附件与切换模式", tint = TextPrimary, modifier = Modifier.size(22.dp))
        }
        if (expanded) {
            Popup(
                popupPositionProvider = AboveComposer,
                onDismissRequest = { expanded = false },
                properties = PopupProperties(focusable = true),
            ) {
                Column(
                    modifier = Modifier.padding(bottom = 12.dp).width(196.dp)
                        .heightIn(max = (LocalConfiguration.current.screenHeightDp * 0.55f).dp)
                        .shadow(10.dp, RoundedCornerShape(18.dp))
                        .background(Card)
                        .border(1.dp, Border, RoundedCornerShape(18.dp))
                        .verticalScroll(rememberScrollState()).padding(6.dp),
                ) {
                    if (showImages) {
                        ComposerMenuItem(Icons.Outlined.PhotoCamera, "相机", "agent.attach-camera", attachEnabled) {
                            expanded = false
                            onCamera()
                        }
                        ComposerMenuItem(Icons.Outlined.Image, "照片", "agent.attach-image", attachEnabled) {
                            expanded = false
                            onPhotos()
                        }
                    }
                    if (showFiles) {
                        ComposerMenuItem(Icons.Outlined.AttachFile, "文件", "agent.attach-file", attachEnabled) {
                            expanded = false
                            onFiles()
                        }
                    }
                    if (showImages || showFiles) HorizontalDivider(Modifier.padding(6.dp), color = Border)
                    ComposerMenuItem(Icons.Outlined.Lightbulb, "计划模式", "agent.plan", planEnabled, plan) {
                        expanded = false
                        onTogglePlan()
                    }
                    ComposerMenuItem(Icons.Outlined.Compress, "压缩上下文", "agent.compact", compactEnabled) {
                        expanded = false
                        onCompact()
                    }
                    if (showBackgroundTasks) {
                        val bgLabel = if (backgroundTaskCount > 0) "后台任务 ($backgroundTaskCount)" else "后台任务"
                        ComposerMenuItem(Icons.Default.Terminal, bgLabel, "agent.background-tasks", true) {
                            expanded = false
                            onOpenBackgroundTasks()
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun ComposerMenuItem(
    icon: ImageVector,
    label: String,
    testTag: String,
    enabled: Boolean,
    checked: Boolean? = null,
    onClick: () -> Unit,
) {
    Row(
        modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp).clip(RoundedCornerShape(12.dp))
            .testTag(testTag).semantics { if (checked != null) selected = checked }
            .alpha(if (enabled) 1f else 0.38f).clickable(enabled = enabled, onClick = onClick)
            .padding(horizontal = 10.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Icon(icon, null, tint = TextPrimary, modifier = Modifier.size(20.dp))
        Text(label, modifier = Modifier.weight(1f), color = TextPrimary, fontSize = 15.sp)
        if (checked == true) Icon(Icons.Default.Check, null, tint = Primary, modifier = Modifier.size(18.dp))
    }
}

@Composable
private fun ComposerLayout(
    expanded: Boolean,
    modifier: Modifier = Modifier,
    attach: @Composable () -> Unit,
    input: @Composable () -> Unit,
    model: @Composable () -> Unit,
    actions: @Composable () -> Unit,
) {
    Layout(
        content = {
            Box { attach() }
            Box { input() }
            Box { model() }
            Box { actions() }
        },
        modifier = modifier,
    ) { measurables, constraints ->
        val gapPx = 6.dp.roundToPx()
        val rowGapPx = 4.dp.roundToPx()
        val textInsetPx = 4.dp.roundToPx()
        val maxW = constraints.maxWidth
        val loose = constraints.copy(minWidth = 0, minHeight = 0)

        if (!expanded) {
            val attachP = measurables[0].measure(loose)
            val modelP = measurables[2].measure(loose)
            val actionsP = measurables[3].measure(loose)
            val inputWidth = (maxW - attachP.width - modelP.width - actionsP.width - gapPx * 3)
                .coerceAtLeast(0)
            val inputP = measurables[1].measure(
                loose.copy(minWidth = inputWidth, maxWidth = inputWidth),
            )
            val totalHeight = maxOf(attachP.height, inputP.height, modelP.height, actionsP.height)
            layout(maxW, totalHeight) {
                var x = 0
                attachP.placeRelative(x, (totalHeight - attachP.height) / 2)
                x += attachP.width + gapPx
                inputP.placeRelative(x, (totalHeight - inputP.height) / 2)
                x += inputP.width + gapPx
                modelP.placeRelative(x, (totalHeight - modelP.height) / 2)
                actionsP.placeRelative(maxW - actionsP.width, (totalHeight - actionsP.height) / 2)
            }
        } else {
            val inputWidth = (maxW - textInsetPx * 2).coerceAtLeast(0)
            val inputP = measurables[1].measure(
                loose.copy(minWidth = inputWidth, maxWidth = inputWidth),
            )
            val attachP = measurables[0].measure(loose)
            val actionsP = measurables[3].measure(loose)
            val maxModelWidth = (maxW - attachP.width - actionsP.width - gapPx * 2)
                .coerceAtLeast(0)
            val modelP = measurables[2].measure(loose.copy(maxWidth = maxModelWidth))
            val row2Height = maxOf(attachP.height, modelP.height, actionsP.height)
            val totalHeight = inputP.height + rowGapPx + row2Height
            layout(maxW, totalHeight) {
                inputP.placeRelative(textInsetPx, 0)
                val row2Top = inputP.height + rowGapPx
                attachP.placeRelative(0, row2Top + (row2Height - attachP.height) / 2)
                modelP.placeRelative(
                    attachP.width + gapPx,
                    row2Top + (row2Height - modelP.height) / 2,
                )
                actionsP.placeRelative(
                    maxW - actionsP.width,
                    row2Top + (row2Height - actionsP.height) / 2,
                )
            }
        }
    }
}

private fun compactChatModelLabel(provider: String, modelId: String): String {
    val raw = modelId.trim()
    if (raw.isEmpty()) return agentModelLabel(provider)
    val withoutPrefix = when (provider.lowercase()) {
        "deepseek" -> raw.removePrefix("deepseek-").removePrefix("DeepSeek-")
        "openai" -> raw.removePrefix("gpt-").removePrefix("GPT-")
        "gemini" -> raw.removePrefix("gemini-").removePrefix("Gemini-")
        "grok" -> raw.removePrefix("grok-").removePrefix("Grok-")
        else -> raw
    }.ifBlank { raw }
    return withoutPrefix.removeSuffix("-preview").ifBlank { withoutPrefix }
}

private fun compactThinkingLevelLabel(level: String): String =
    if (level == "auto") "默认" else agentThinkingLevelLabel(level)

@OptIn(ExperimentalMaterial3Api::class, ExperimentalLayoutApi::class, ExperimentalComposeUiApi::class)
@Composable
private fun AgentModelSelector(
    selectedModel: String,
    models: List<String>,
    modelNames: Map<String, String>,
    initialized: Boolean,
    enabled: Boolean,
    compact: Boolean,
    locked: Boolean,
    effectiveChatModel: AgentChatModel?,
    followsSettings: Boolean,
    defaultChatModel: AgentChatModel?,
    modelCatalog: AgentProviderCatalogResponse?,
    catalogLoading: Boolean,
    catalogError: String?,
    onLoadCatalog: () -> Unit,
    onSelectModel: (String) -> Unit,
    onSelectChatModel: (String) -> Unit,
    onSelectThinkingLevel: (String) -> Unit,
) {
    var expanded by remember { mutableStateOf(false) }
    val context = LocalContext.current
    val keyboardController = LocalSoftwareKeyboardController.current
    Row(
        modifier = Modifier
            .height(32.dp)
            .clip(RoundedCornerShape(10.dp))
            .testTag("agent.modelSelector")
            .clickable {
                when {
                    enabled -> {
                        keyboardController?.hide()
                        expanded = true
                    }
                    locked -> Toast.makeText(
                        context,
                        "已有对话只能修改具体模型和思考强度",
                        Toast.LENGTH_SHORT,
                    ).show()
                }
            }
            .padding(horizontal = if (compact) 6.dp else 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(if (compact) 0.dp else 5.dp),
    ) {
        if (initialized) {
            Icon(
                painter = painterResource(agentModelIcon(selectedModel)),
                contentDescription = modelNames[selectedModel] ?: agentModelLabel(selectedModel),
                tint = agentModelIconTint(selectedModel),
                modifier = Modifier.size(if (compact) 20.dp else 17.dp),
            )
            if (!compact) {
                if (effectiveChatModel != null) {
                    Text(
                        text = compactChatModelLabel(selectedModel, effectiveChatModel.id),
                        style = MaterialTheme.typography.labelLarge,
                        color = TextPrimary,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f, fill = false),
                    )
                    Text(
                        text = compactThinkingLevelLabel(effectiveChatModel.thinkingLevel),
                        style = MaterialTheme.typography.labelMedium,
                        color = TextSubtle,
                        maxLines = 1,
                    )
                } else {
                    Text(
                        text = modelNames[selectedModel] ?: agentModelLabel(selectedModel),
                        style = MaterialTheme.typography.labelLarge,
                        color = TextPrimary,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        } else {
            Spacer(modifier = Modifier.size(if (compact) 20.dp else 17.dp))
        }
    }
    if (expanded) {
        val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
        var contentHeightPx by remember { mutableIntStateOf(0) }
        SyncExpandedBottomSheetOnHeightChange(
            sheetState = sheetState,
            contentHeightPx = contentHeightPx,
            onUnexpectedHidden = { expanded = false },
        )
        // 等底部弹窗完成首帧展开后再拉取模型目录，避免打开动画期间高度突变引起锚点异常关闭。
        LaunchedEffect(sheetState, selectedModel) {
            snapshotFlow { sheetState.currentValue }.first { it != SheetValue.Hidden }
            if (modelCatalog == null && !catalogLoading) {
                onLoadCatalog()
            }
        }
        ModalBottomSheet(
            onDismissRequest = { expanded = false },
            sheetState = sheetState,
            containerColor = Card,
            contentWindowInsets = { WindowInsets.statusBars },
            modifier = Modifier
                .semantics { testTagsAsResourceId = true }
                .testTag("agent.modelSheet"),
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .onSizeChanged { contentHeightPx = it.height }
                    .navigationBarsPadding()
                    .verticalScroll(rememberScrollState()),
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(start = 20.dp, end = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        text = "模型与思考设置",
                        style = MaterialTheme.typography.titleMedium,
                        color = TextPrimary,
                        fontWeight = FontWeight.SemiBold,
                        modifier = Modifier.weight(1f),
                    )
                    TextButton(
                        onClick = { expanded = false },
                        modifier = Modifier.testTag("agent.modelSheet.done"),
                    ) {
                        Text("完成", fontWeight = FontWeight.SemiBold)
                    }
                }
                Spacer(modifier = Modifier.height(6.dp))
                if (locked) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 20.dp)
                            .clip(RoundedCornerShape(12.dp))
                            .background(CardVariant.copy(alpha = 0.72f))
                            .padding(horizontal = 12.dp, vertical = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Icon(
                            painter = painterResource(agentModelIcon(selectedModel)),
                            contentDescription = null,
                            tint = agentModelIconTint(selectedModel),
                            modifier = Modifier.size(18.dp),
                        )
                        Text(
                            text = modelNames[selectedModel] ?: agentModelLabel(selectedModel),
                            style = MaterialTheme.typography.bodyMedium,
                            color = TextPrimary,
                            fontWeight = FontWeight.SemiBold,
                        )
                        Spacer(modifier = Modifier.weight(1f))
                        Text(
                            text = "已有对话不可更换提供商",
                            style = MaterialTheme.typography.labelSmall,
                            color = TextSubtle,
                        )
                    }
                } else {
                    Text(
                        text = "模型提供商",
                        style = MaterialTheme.typography.labelMedium,
                        color = TextSubtle,
                        modifier = Modifier.padding(horizontal = 20.dp),
                    )
                    Spacer(modifier = Modifier.height(8.dp))
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 20.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        models.chunked(2).forEach { rowModels ->
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                rowModels.forEach { model ->
                                    val selected = model == selectedModel
                                    val chipShape = RoundedCornerShape(12.dp)
                                    Row(
                                        modifier = Modifier
                                            .weight(1f)
                                            .clip(chipShape)
                                            .background(if (selected) PrimaryContainer.copy(alpha = 0.75f) else Card)
                                            .border(
                                                width = 1.dp,
                                                color = if (selected) Primary else Border,
                                                shape = chipShape,
                                            )
                                            .testTag("agent.modelProvider.$model")
                                            .clickable { onSelectModel(model) }
                                            .padding(horizontal = 12.dp, vertical = 10.dp),
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                                    ) {
                                        Icon(
                                            painter = painterResource(agentModelIcon(model)),
                                            contentDescription = null,
                                            tint = agentModelIconTint(model),
                                            modifier = Modifier.size(18.dp),
                                        )
                                        Text(
                                            text = modelNames[model] ?: agentModelLabel(model),
                                            style = MaterialTheme.typography.bodyMedium,
                                            color = if (selected) Primary else TextPrimary,
                                            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                            modifier = Modifier.weight(1f),
                                        )
                                    }
                                }
                                if (rowModels.size == 1) {
                                    Spacer(modifier = Modifier.weight(1f))
                                }
                            }
                        }
                    }
                }
                val selectedOption = modelCatalog?.models?.firstOrNull { it.id == effectiveChatModel?.id }
                val levels = buildList {
                    addAll(
                        selectedOption?.thinkingLevels
                            ?: effectiveChatModel?.thinkingLevels.orEmpty()
                    )
                    if (selectedModel != "deepseek") add("auto")
                    if (isEmpty()) addAll(listOf("low", "medium", "high"))
                }.distinct()
                HorizontalDivider(Modifier.padding(horizontal = 20.dp, vertical = 12.dp), color = Border)
                Text(
                    text = "思考强度",
                    style = MaterialTheme.typography.labelMedium,
                    color = TextSubtle,
                    modifier = Modifier.padding(horizontal = 20.dp),
                )
                Spacer(modifier = Modifier.height(8.dp))
                FlowRow(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 20.dp),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    levels.forEach { level ->
                        val selected = effectiveChatModel?.thinkingLevel == level
                        val levelShape = RoundedCornerShape(10.dp)
                        Box(
                            contentAlignment = Alignment.Center,
                            modifier = Modifier
                                .heightIn(min = 36.dp)
                                .widthIn(min = 64.dp)
                                .clip(levelShape)
                                .background(if (selected) PrimaryContainer.copy(alpha = 0.75f) else Card)
                                .border(
                                    width = 1.dp,
                                    color = if (selected) Primary else Border,
                                    shape = levelShape,
                                )
                                .testTag("agent.thinkingLevel.$level")
                                .clickable { onSelectThinkingLevel(level) }
                                .padding(horizontal = 14.dp, vertical = 8.dp),
                        ) {
                            Text(
                                text = agentThinkingLevelLabel(level, selectedOption) + if (level != "auto" && selectedOption?.inferred == true) "（推断）" else "",
                                style = MaterialTheme.typography.labelLarge,
                                color = if (selected) Primary else TextPrimary,
                                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                            )
                        }
                    }
                }
                HorizontalDivider(Modifier.padding(horizontal = 20.dp, vertical = 12.dp), color = Border)
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 20.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(
                        text = "具体模型",
                        style = MaterialTheme.typography.labelMedium,
                        color = TextSubtle,
                    )
                    if (catalogLoading) {
                        LoadingSpinner(modifier = Modifier.size(13.dp), strokeWidth = 1.8.dp)
                        Text(
                            text = "加载目录中…",
                            style = MaterialTheme.typography.labelSmall,
                            color = TextSubtle,
                        )
                    }
                }
                Spacer(modifier = Modifier.height(6.dp))
                if (!catalogError.isNullOrBlank() && !catalogLoading) {
                    Text(
                        text = catalogError,
                        style = MaterialTheme.typography.bodySmall,
                        color = Danger,
                        modifier = Modifier.padding(horizontal = 20.dp, vertical = 4.dp),
                    )
                }
                val options = when {
                    modelCatalog?.models?.isNotEmpty() == true -> modelCatalog.models
                    effectiveChatModel != null -> listOf(
                        com.arloor.tuka.core.agent.AgentModelOption(
                            id = effectiveChatModel.id,
                            thinkingLevels = effectiveChatModel.thinkingLevels,
                            defaultThinking = effectiveChatModel.thinkingLevel,
                        ),
                    )
                    else -> emptyList()
                }
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = 12.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(12.dp))
                            .background(if (followsSettings) PrimaryContainer.copy(alpha = 0.7f) else Color.Transparent)
                            .testTag("agent.chatModel.followSettings")
                            .clickable { onSelectChatModel("") }
                            .padding(horizontal = 12.dp, vertical = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = "跟随设置",
                                style = MaterialTheme.typography.bodyMedium,
                                color = if (followsSettings) Primary else TextPrimary,
                                fontWeight = if (followsSettings) FontWeight.SemiBold else FontWeight.Medium,
                            )
                            Text(
                                text = defaultChatModel?.let { "${it.id} · ${agentThinkingLevelLabel(it.thinkingLevel)}" }
                                    ?: "当前实例默认",
                                style = MaterialTheme.typography.bodySmall,
                                color = TextSubtle,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                        if (followsSettings) {
                            Icon(Icons.Default.Check, null, tint = Primary, modifier = Modifier.size(18.dp))
                        }
                    }
                    options.forEach { option ->
                        val selected = !followsSettings && effectiveChatModel?.id == option.id
                        val hasDistinctName = option.name.isNotEmpty() && option.name != option.id
                        val desc = buildList {
                            if (hasDistinctName) add(option.id)
                            if (option.defaultThinking.isNotBlank()) {
                                val inferredSuffix = if (option.inferred) "（推断）" else ""
                                add("${agentThinkingLevelLabel(option.defaultThinking, option)}$inferredSuffix")
                            }
                        }.joinToString(" · ")
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(12.dp))
                                .background(if (selected) PrimaryContainer.copy(alpha = 0.7f) else Color.Transparent)
                                .testTag("agent.chatModel.${option.id}")
                                .clickable { onSelectChatModel(option.id) }
                                .padding(horizontal = 12.dp, vertical = 10.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Column(modifier = Modifier.weight(1f)) {
                                Text(
                                    text = if (hasDistinctName) option.name else option.id,
                                    style = MaterialTheme.typography.bodyMedium,
                                    color = if (selected) Primary else TextPrimary,
                                    fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                                if (desc.isNotBlank()) {
                                    Text(
                                        text = desc,
                                        style = MaterialTheme.typography.bodySmall,
                                        color = TextSubtle,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                            }
                            if (selected) {
                                Icon(Icons.Default.Check, null, tint = Primary, modifier = Modifier.size(18.dp))
                            }
                        }
                    }
                }
                Spacer(modifier = Modifier.height(20.dp))
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class, ExperimentalComposeUiApi::class)
@Composable
private fun AgentProjectSelector(
    projects: List<AgentProject>,
    selectedProjectId: String,
    selectedProjectFallbackName: String = "",
    locked: Boolean,
    offline: Boolean = false,
    compact: Boolean,
    onSelectProject: (String) -> Unit,
) {
    var expanded by remember { mutableStateOf(false) }
    val context = LocalContext.current
    val label = projectDisplayName(projects, selectedProjectId, selectedProjectFallbackName)
    val selected = projects.firstOrNull { it.id == selectedProjectId }
    val offlineUnavailable = offline && projects.isEmpty()
    val hint = when {
        offlineUnavailable -> "当前节点离线，重连或切换节点后可拉取项目列表"
        selectedProjectId.isBlank() -> "使用当前 Tuka 实例的默认目录"
        selected != null -> selected.rootHint().takeIf { it.isNotBlank() && it != selected.name }
        else -> null
    }
    val options = buildList {
        add(Triple("", DEFAULT_PROJECT_NAME, "使用当前 Tuka 实例的默认目录"))
        projects.forEach { project ->
            add(
                Triple(
                    project.id,
                    project.name,
                    project.rootHint().takeIf { it.isNotBlank() && it != project.name }.orEmpty(),
                ),
            )
        }
    }
    Column(horizontalAlignment = if (compact) Alignment.Start else Alignment.CenterHorizontally) {
        if (!compact) {
            Text(
                text = "在哪个项目里开始？",
                style = MaterialTheme.typography.titleSmall,
                color = TextPrimary,
            )
            Spacer(modifier = Modifier.height(4.dp))
            Text(
                text = "对话会绑定到所选项目，开始后不能再切换。",
                style = MaterialTheme.typography.bodySmall,
                color = TextSubtle,
                textAlign = TextAlign.Center,
            )
            Spacer(modifier = Modifier.height(10.dp))
        }
        Row(
            modifier = Modifier
                .then(if (compact) Modifier else Modifier.fillMaxWidth())
                .clip(RoundedCornerShape(if (compact) 999.dp else 16.dp))
                .background(Card)
                .border(1.dp, Border, RoundedCornerShape(if (compact) 999.dp else 16.dp))
                .clickable {
                    when {
                        locked -> Toast.makeText(context, "已有对话不能切换项目", Toast.LENGTH_SHORT).show()
                        offlineUnavailable -> Toast.makeText(context, "当前节点离线，暂无法获取项目列表", Toast.LENGTH_SHORT).show()
                        else -> expanded = true
                    }
                }
                .padding(horizontal = if (compact) 10.dp else 14.dp, vertical = if (compact) 7.dp else 12.dp)
                .testTag("agent.project.picker")
                .semantics { testTagsAsResourceId = true },
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Icon(
                imageVector = Icons.Filled.FolderOpen,
                contentDescription = null,
                tint = Primary,
                modifier = Modifier.size(if (compact) 16.dp else 20.dp),
            )
            Column(modifier = Modifier.then(if (compact) Modifier else Modifier.weight(1f))) {
                Text(
                    text = label,
                    style = if (compact) MaterialTheme.typography.labelLarge else MaterialTheme.typography.bodyLarge,
                    color = TextPrimary,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                if (!compact && !hint.isNullOrBlank()) {
                    Text(
                        text = hint,
                        style = MaterialTheme.typography.bodySmall,
                        color = TextSubtle,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
            if (!locked) {
                Icon(
                    imageVector = Icons.Default.KeyboardArrowDown,
                    contentDescription = "选择项目",
                    tint = TextSubtle,
                    modifier = Modifier.size(16.dp),
                )
            }
        }
    }
    if (expanded) {
        val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
        var contentHeightPx by remember { mutableIntStateOf(0) }
        SyncExpandedBottomSheetOnHeightChange(
            sheetState = sheetState,
            contentHeightPx = contentHeightPx,
            onUnexpectedHidden = { expanded = false },
        )
        ModalBottomSheet(
            onDismissRequest = { expanded = false },
            sheetState = sheetState,
            containerColor = Card,
            contentWindowInsets = { WindowInsets.statusBars },
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .onSizeChanged { contentHeightPx = it.height }
                    .navigationBarsPadding()
                    .verticalScroll(rememberScrollState()),
            ) {
                Text(
                    text = "选择项目",
                    style = MaterialTheme.typography.titleSmall,
                    color = TextPrimary,
                    modifier = Modifier.padding(horizontal = 20.dp),
                )
                Spacer(modifier = Modifier.height(4.dp))
                options.forEach { (id, name, optionHint) ->
                    val isSelected = id == selectedProjectId
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clickable {
                                expanded = false
                                onSelectProject(id)
                            }
                            .padding(horizontal = 20.dp, vertical = 13.dp)
                            .testTag(if (id.isBlank()) "agent.project.option.default" else "agent.project.option.$id")
                            .semantics { testTagsAsResourceId = true },
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Icon(
                            imageVector = Icons.Filled.FolderOpen,
                            contentDescription = null,
                            tint = if (isSelected) Primary else TextSubtle,
                            modifier = Modifier.size(22.dp),
                        )
                        Spacer(modifier = Modifier.width(12.dp))
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = name,
                                style = MaterialTheme.typography.bodyLarge,
                                color = if (isSelected) Primary else TextPrimary,
                            )
                            if (optionHint.isNotBlank()) {
                                Text(
                                    text = optionHint,
                                    style = MaterialTheme.typography.bodySmall,
                                    color = TextSubtle,
                                )
                            }
                        }
                        if (isSelected) {
                            Icon(
                                imageVector = Icons.Default.Check,
                                contentDescription = null,
                                tint = Primary,
                                modifier = Modifier.size(20.dp),
                            )
                        }
                    }
                }
                Text(
                    text = "项目目录请在桌面端创建与管理",
                    style = MaterialTheme.typography.bodySmall,
                    color = TextSubtle,
                    modifier = Modifier.padding(horizontal = 20.dp, vertical = 12.dp),
                )
                Spacer(modifier = Modifier.height(12.dp))
            }
        }
    }
}

// Activity recreation keeps editable text, Plan and scroll anchors in the
// target-scoped ViewModel, not in a Bundle or persisted operation receipt.
internal class ComposerMemory {
    val drafts = mutableMapOf<String, androidx.compose.foundation.text.input.TextFieldState>()
    val plan = mutableMapOf<String, androidx.compose.runtime.MutableState<Boolean>>()
    val scroll = mutableMapOf<String, ConversationScrollPosition>()
    fun clear() { drafts.clear(); plan.clear(); scroll.clear() }
}

internal data class ConversationScrollPosition(
    val key: String?,
    val eventIndex: Int,
    val offset: Int,
    val followOutput: Boolean,
)

internal data class ViewerImage(
    val url: String,
    val contentDescription: String,
)

private data class ImageViewerSelection(
    val images: List<ViewerImage>,
    val initialIndex: Int,
)

private data class ConversationImageGallery(
    val images: List<ViewerImage>,
    val offsets: Map<String, Int>,
)

private const val DRAFT_SCROLL_KEY = "draft"
private const val MAX_AGENT_ATTACHMENTS = 4

internal fun lastUserEventIndex(events: List<AgentEvent>): Int? =
    events.indexOfLast { it.isUser }.takeIf { it >= 0 }

internal data class ToolPartLocation(
    val eventIndex: Int,
    val partIndex: Int,
)

internal data class ToolExecution(
    val call: AgentPart?,
    val result: AgentPart?,
    val callLocation: ToolPartLocation?,
    val resultLocation: ToolPartLocation?,
    val invocationId: String? = null,
    val coding: CodingProgress? = null,
)

internal data class ToolExecutionIndex(
    val byCallLocation: Map<ToolPartLocation, ToolExecution>,
    val unmatchedResults: Map<ToolPartLocation, ToolExecution>,
    val matchedResultLocations: Set<ToolPartLocation>,
)

private data class MutableToolExecution(
    val call: AgentPart,
    val callLocation: ToolPartLocation,
    val invocationId: String? = null,
    var result: AgentPart? = null,
    var resultLocation: ToolPartLocation? = null,
)

/** 使用 invocationId + callId 精确关联调用与返回，避免并行工具或跨轮调用串线。 */
internal fun buildToolExecutionIndex(
    events: List<AgentEvent>,
    earlyToolResults: List<AgentEarlyToolResult> = emptyList(),
    subagentTaskUpdates: Map<String, SubagentTaskUpdate> = emptyMap(),
    codingProgress: Map<SubagentProgressKey, CodingProgress> = emptyMap(),
    sessionId: String? = null,
): ToolExecutionIndex {
    val calls = mutableMapOf<ToolPartLocation, MutableToolExecution>()
    val pending = mutableMapOf<Pair<String, String>, MutableList<MutableToolExecution>>()
    val unmatchedResults = mutableMapOf<ToolPartLocation, ToolExecution>()
    val matchedResults = mutableSetOf<ToolPartLocation>()

    events.forEachIndexed { eventIndex, event ->
        event.parts.forEachIndexed { partIndex, part ->
            val location = ToolPartLocation(eventIndex, partIndex)
            val invocationId = event.invocationId?.takeIf { it.isNotBlank() }
            val callId = part.callId?.takeIf { it.isNotBlank() }
            val invocationKey = if (invocationId != null && callId != null) {
                invocationId to callId
            } else {
                null
            }

            when {
                part.isToolCall -> {
                    val execution = MutableToolExecution(part, location, invocationId = invocationId)
                    calls[location] = execution
                    if (invocationKey != null) {
                        pending.getOrPut(invocationKey) { mutableListOf() } += execution
                    }
                }
                part.isToolResult -> {
                    val matchingCall = invocationKey
                        ?.let(pending::get)
                        ?.asReversed()
                        ?.firstOrNull { it.result == null }
                    if (matchingCall != null) {
                        matchingCall.result = part
                        matchingCall.resultLocation = location
                        matchedResults += location
                    } else {
                        unmatchedResults[location] = ToolExecution(
                            call = null,
                            result = part,
                            callLocation = null,
                            resultLocation = location,
                            invocationId = invocationId,
                        )
                    }
                }
            }
        }
    }

    if (earlyToolResults.isNotEmpty()) {
        for (execution in calls.values) {
            if (execution.result != null) continue
            val callId = execution.call.callId?.takeIf { it.isNotBlank() } ?: continue
            val invocationId = execution.invocationId.orEmpty()
            val early = earlyToolResults.firstOrNull {
                it.callId == callId && it.invocationId == invocationId
            } ?: earlyToolResults.firstOrNull {
                it.callId == callId && (invocationId.isBlank() || it.invocationId.isBlank())
            } ?: continue
            execution.result = AgentPart(
                type = "tool_result",
                name = early.name.ifBlank { execution.call.name },
                callId = callId,
                result = early.result,
            )
        }
    }

    if (subagentTaskUpdates.isNotEmpty()) {
        for (execution in calls.values) {
            val toolName = execution.call.name ?: execution.result?.name
            if (!isSubagentToolName(toolName)) continue
            val callId = execution.call.callId ?: execution.result?.callId
            val existingResult = execution.result?.result
            val activeTaskId = activeBackgroundSubagentTaskId(existingResult)
            val update = lookupSubagentTaskUpdate(
                cache = subagentTaskUpdates,
                invocationId = execution.invocationId,
                callId = callId,
                taskId = activeTaskId,
            ) ?: continue
            if (update.completed) {
                if (execution.result == null || activeTaskId != null) {
                    execution.result = AgentPart(
                        type = "tool_result",
                        name = toolName,
                        callId = callId ?: update.callId,
                        result = materializeSubagentTaskResult(existingResult, update),
                    )
                }
            } else if (execution.result == null && toolName == "coding_agent" && update.result != null) {
                execution.result = AgentPart(type = "tool_result", name = toolName, callId = callId, result = update.result)
            } else if (activeTaskId != null) {
                execution.result = execution.result?.copy(
                    result = materializeSubagentTaskResult(existingResult, update),
                )
            }
        }
    }

    return ToolExecutionIndex(
        byCallLocation = calls.mapValues { (_, execution) ->
            ToolExecution(
                call = execution.call,
                result = execution.result,
                callLocation = execution.callLocation,
                resultLocation = execution.resultLocation,
                invocationId = execution.invocationId,
                coding = if (isSubagentToolName(execution.call?.name ?: execution.result?.name) && sessionId != null) {
                    codingProgress[SubagentProgressKey(sessionId, execution.invocationId.orEmpty(), (execution.call?.callId ?: execution.result?.callId).orEmpty())]
                } else null,
            )
        },
        unmatchedResults = unmatchedResults,
        matchedResultLocations = matchedResults,
    )
}

@Composable
private fun AgentEmptyState(
    projects: List<AgentProject>,
    selectedProjectId: String,
    selectedProjectFallbackName: String = "",
    projectEditable: Boolean,
    targetOffline: Boolean = false,
    onSelectProject: (String) -> Unit,
) {
    BoxWithConstraints(modifier = Modifier.fillMaxSize()) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .heightIn(min = maxHeight)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 24.dp, vertical = SpacingMd),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.Center,
        ) {
            Icon(
                imageVector = Icons.Default.AutoAwesome,
                contentDescription = null,
                tint = Primary,
                modifier = Modifier.size(40.dp),
            )
            Spacer(modifier = Modifier.height(SpacingSm))
            Text(
                text = "今天想一起探索什么？",
                style = MaterialTheme.typography.titleLarge,
                color = TextPrimary,
                textAlign = TextAlign.Center,
            )
            Spacer(modifier = Modifier.height(SpacingXs))
            Text(
                text = "我可以思考复杂问题、搜索实时信息、阅读网页，并将结果整理成清晰的答案。",
                style = MaterialTheme.typography.bodySmall,
                color = TextMuted,
                textAlign = TextAlign.Center,
            )
            Spacer(modifier = Modifier.height(SpacingMd))
            AgentProjectSelector(
                projects = projects,
                selectedProjectId = selectedProjectId,
                selectedProjectFallbackName = selectedProjectFallbackName,
                locked = !projectEditable,
                offline = targetOffline,
                compact = false,
                onSelectProject = onSelectProject,
            )
        }
    }
}

@Composable
private fun PendingImagePreview(
    image: PendingAgentImage,
    activeTarget: TukaTarget,
    sessionId: String?,
    onOpen: () -> Unit,
    onRemove: () -> Unit,
) {
    Box(
        modifier = Modifier
            .size(76.dp)
            .clip(RoundedCornerShape(12.dp))
            .border(
                1.dp,
                MaterialTheme.colorScheme.outline.copy(alpha = 0.5f),
                RoundedCornerShape(12.dp),
            )
            .clickable(onClick = onOpen)
            .testTag("agent.pending-image"),
    ) {
        StableUrlImage(
            url = image.url,
            activeTarget = activeTarget,
            sessionId = sessionId,
            thumbnailWidth = 320,
            contentDescription = "${image.name}，点击放大查看",
            modifier = Modifier.fillMaxSize(),
        )
        IconButton(
            onClick = onRemove,
            modifier = Modifier.align(Alignment.TopEnd).size(24.dp).background(Color.Black.copy(alpha = 0.58f), CircleShape),
        ) {
            Icon(Icons.Default.Close, contentDescription = "移除 ${image.name}", tint = Color.White, modifier = Modifier.size(14.dp))
        }
    }

}

@Composable
private fun PendingFilePreview(
    file: PendingAgentFile,
    onRemove: () -> Unit,
) {
    Row(
        modifier = Modifier
            .widthIn(max = 280.dp)
            .clip(RoundedCornerShape(12.dp))
            .background(MaterialTheme.colorScheme.surfaceVariant)
            .border(
                1.dp,
                MaterialTheme.colorScheme.outline.copy(alpha = 0.5f),
                RoundedCornerShape(12.dp),
            )
            .padding(start = 10.dp, end = 2.dp, top = 5.dp, bottom = 5.dp)
            .testTag("agent.pending-file"),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Icon(Icons.Outlined.AttachFile, contentDescription = null, tint = Primary, modifier = Modifier.size(16.dp))
        Text(
            text = file.name,
            style = MaterialTheme.typography.labelMedium,
            color = TextPrimary,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f, fill = false),
        )
        IconButton(onClick = onRemove, modifier = Modifier.size(26.dp)) {
            Icon(Icons.Default.Close, contentDescription = "移除 ${file.name}", tint = TextSubtle, modifier = Modifier.size(14.dp))
        }
    }
}

@Composable
internal fun StableUrlImage(
    url: String,
    activeTarget: TukaTarget,
    sessionId: String? = null,
    thumbnailWidth: Int? = null,
    contentDescription: String,
    modifier: Modifier = Modifier,
    contentScale: ContentScale = ContentScale.Crop,
    onIntrinsicAspectRatio: ((Float) -> Unit)? = null,
    lightbox: Boolean = false,
) {
    val context = LocalContext.current
    val resolved = remember(url, activeTarget.id, activeTarget.baseUrl, sessionId, thumbnailWidth) {
        AgentImageProxy.resolve(
            rawSource = url,
            target = activeTarget,
            sessionId = sessionId,
            thumbnailWidth = thumbnailWidth,
        )
    }
    if (resolved == null) {
        Box(
            modifier = modifier.background(TextMuted.copy(alpha = 0.12f)),
            contentAlignment = Alignment.Center,
        ) {
            Text("图片地址无效", style = MaterialTheme.typography.labelSmall, color = TextSubtle)
        }
        return
    }
    val prewarm = remember(resolved.cacheKey, lightbox) {
        if (lightbox && thumbnailWidth == null) AgentImageProxy.originalPrewarm(resolved.cacheKey) else null
    }
    var waitingForPrewarm by remember(prewarm) { mutableStateOf(prewarm?.isActive == true) }
    if (waitingForPrewarm) {
        LaunchedEffect(prewarm) {
            prewarm?.join()
            waitingForPrewarm = false
        }
        Box(modifier = modifier, contentAlignment = Alignment.Center) {
            DelayedAgentImageSpinner()
        }
        return
    }

    val request = remember(resolved.cacheKey, lightbox) {
        ImageRequest.Builder(context)
            .data(resolved.coilData)
            .memoryCacheKey(resolved.cacheKey)
            .diskCacheKey(resolved.cacheKey)
            .apply {
                if (lightbox && resolved.kind == ResolvedAgentAssetKind.EXTERNAL_PROXY) size(Size.ORIGINAL)
            }
            .crossfade(!lightbox)
            .build()
    }
    SubcomposeAsyncImage(
        model = request,
        contentDescription = contentDescription,
        contentScale = contentScale,
        modifier = modifier,
        onSuccess = { state ->
            val drawable = state.result.drawable
            if (drawable.intrinsicWidth > 0 && drawable.intrinsicHeight > 0) {
                onIntrinsicAspectRatio?.invoke(drawable.intrinsicWidth.toFloat() / drawable.intrinsicHeight)
            }
        },
        loading = {
            Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                DelayedAgentImageSpinner()
            }
        },
        error = { Box(Modifier.fillMaxSize().background(TextMuted.copy(alpha = 0.12f)), contentAlignment = Alignment.Center) { Text("图片加载失败", style = MaterialTheme.typography.labelSmall, color = TextSubtle) } },
    )
}

@Composable
internal fun UserEventMessage(
    event: AgentEvent,
    eventIndex: Int,
    activeTarget: TukaTarget,
    sessionId: String?,
    onRollback: (() -> Unit)? = null,
    onImageOpen: (List<ViewerImage>, Int) -> Unit,
    onFileOpen: (url: String, name: String, mimeType: String) -> Unit,
) {
    val workCommand = remember(event.text, event.mode) {
        parseWorkCommand(event.text) ?: if (event.mode == "plan") WorkCommand(WorkCommandKind.Plan, "Plan", event.text) else null
    }
    val body = workCommand?.body ?: event.text
    val userImages = event.parts.filter { it.isImage }.mapNotNull { part ->
        val source = part.url ?: part.data?.let { "data:${part.mimeType ?: "image/png"};base64,$it" }
        source?.let { ViewerImage(it, part.name ?: "上传的图片") }
    }
    Column(
        modifier = Modifier.fillMaxWidth(),
        horizontalAlignment = Alignment.End,
        verticalArrangement = Arrangement.spacedBy(SpacingSm),
    ) {
        userImages.forEachIndexed { imageIndex, image ->
            UserMessageImage(
                url = image.url,
                activeTarget = activeTarget,
                sessionId = sessionId,
                contentDescription = image.contentDescription,
                onClick = { onImageOpen(userImages, imageIndex) },
                modifier = Modifier.testTag("agent.user-image.$eventIndex.$imageIndex"),
            )
        }
        event.parts.filter { it.isFile }.forEachIndexed { fileIndex, part ->
            part.url?.let { fileUrl ->
                UserMessageFile(
                    name = part.name ?: "文件",
                    onClick = { onFileOpen(fileUrl, part.name ?: "attachment", part.mimeType ?: "*/*") },
                    modifier = Modifier.testTag("agent.user-file.$eventIndex.$fileIndex"),
                )
            }
        }
        if (event.text.isNotEmpty()) {
            Column(
                modifier = Modifier
                    .widthIn(max = 312.dp)
                    .background(
                        color = MaterialTheme.colorScheme.onSurface.copy(alpha = 0.065f),
                        shape = RoundedCornerShape(20.dp),
                    )
                    .padding(horizontal = SpacingLg, vertical = 10.dp)
                    .testTag("agent.user-text-bubble.$eventIndex"),
            ) {
                if (workCommand != null) WorkBadge(workCommand.label, emphasized = true)
                if (body.isNotEmpty()) {
                    SelectionContainer {
                        Text(text = body, style = ChatUserTextStyle, color = TextPrimary)
                    }
                }
            }
        }
        val copyableText = workCommand?.let { listOf(it.label, it.body).filter(String::isNotEmpty).joinToString("\n") }
            ?: event.text.trim()
        if (copyableText.isNotEmpty() || onRollback != null) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(SpacingXs),
            ) {
                if (copyableText.isNotEmpty()) {
                    MessageCopyButton(copyableText, contentDescription = "复制问题内容")
                }
                if (onRollback != null) {
                    MessageActionButton(
                        icon = Icons.Default.Edit,
                        label = "编辑",
                        contentDescription = "回滚并编辑",
                        onClick = onRollback,
                        modifier = Modifier.testTag("agent.rollback.$eventIndex"),
                    )
                }
            }
        }
    }
}

@Composable
internal fun AssistantMessageItem(
    item: AgentTimelineItem.AssistantMessage,
    activeTarget: TukaTarget,
    sessionId: String?,
    markdownRenderer: io.noties.markwon.Markwon,
    imageDimensions: Map<String, ImageDimension>,
    onAnswerImageOpen: (ViewerImage) -> Unit,
    onFileOpen: (url: String, name: String, mimeType: String) -> Unit,
    cache: ChatMarkdownCache? = null,
    row: ChatRow? = null,
) {
    val event = item.event
    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(SpacingSm),
    ) {
        if (event.parts.isEmpty() && event.partial) {
            TypingIndicator()
        }
        var pastText = false
        event.parts.forEach { part ->
            if (part.isText) {
                pastText = true
            } else if ((pastText && row?.last == false) || (!pastText && row?.continuation == true)) {
                // Keep attachments before/after the text on the first/last row only.
                return@forEach
            }
            when {
                part.isImage -> {
                    val imgSource = part.url ?: part.data?.let { "data:${part.mimeType ?: "image/png"};base64,$it" }
                    if (!imgSource.isNullOrBlank()) {
                        val desc = part.name ?: "图片"
                        UserMessageImage(
                            url = imgSource,
                            activeTarget = activeTarget,
                            sessionId = sessionId,
                            contentDescription = desc,
                            onClick = { onAnswerImageOpen(ViewerImage(imgSource, desc)) },
                        )
                    }
                }
                part.isFile -> {
                    part.url?.let { fileUrl ->
                        UserMessageFile(
                            name = part.name ?: "文件",
                            onClick = { onFileOpen(fileUrl, part.name ?: "attachment", part.mimeType ?: "*/*") },
                        )
                    }
                }
                part.isText && !part.text.isNullOrEmpty() -> MarkdownText(
                    markdown = part.text,
                    renderer = markdownRenderer,
                    activeTarget = activeTarget,
                    sessionId = sessionId,
                    imageDimensions = imageDimensions,
                    streaming = event.partial,
                    cache = cache,
                    blockRange = row?.blocks,
                    tableRows = row?.slice?.tableRows,
                    tableKey = if (row?.slice?.tableRows != null) "${item.key}:${row.blocks?.first}" else null,
                    onImageClick = { url, alt -> onAnswerImageOpen(ViewerImage(url, alt)) },
                )
            }
        }
        if (row?.last == false) return@Column
        if (event.error != null) {
            NoticeBanner(
                text = formatStructured(event.error),
                tone = BannerTone.Error,
            )
        }
        if (!event.partial) {
            AssistantMessageTools(
                copyableText = event.text.trim(),
                usage = item.aggregatedUsage,
            )
        }
    }
}

@Composable
internal fun ActivityGroupItem(
    nestedTodos: (@Composable () -> Unit)?,
    item: AgentTimelineItem.ActivityGroup,
    sessionId: String?,
    subagentSteps: Map<SubagentProgressKey, Map<Int, SubagentStep>>,
    sessionRunning: Boolean,
    selectedSubagent: SelectedSubagentRef?,
    expandedSections: MutableMap<String, Boolean>,
    onOpenSubagent: (ToolExecution) -> Unit,
) {
    val canHavePendingWork = sessionRunning && item.isInTailAssistantTurn
    val isTailActive = sessionRunning && item.isTailGroup
    val allProminent = item.steps.isNotEmpty() && item.steps.all { step ->
        if (step !is ActivityStep.ToolCall) return@all false
        val toolName = step.execution.call?.name ?: step.execution.result?.name
        isSubagentToolName(toolName) || parseAnsweredAskUser(step.execution) != null
    }

    @Composable
    fun RenderSubagent(execution: ToolExecution) {
        val invId = execution.invocationId.orEmpty()
        val callId = (execution.call?.callId ?: execution.result?.callId).orEmpty()
        val liveSteps = if (!sessionId.isNullOrBlank() && invId.isNotBlank() && callId.isNotBlank()) {
            subagentSteps[SubagentProgressKey(sessionId, invId, callId)]
        } else {
            null
        }
        val isSelected = selectedSubagent != null &&
            ((execution.callLocation != null && selectedSubagent.callLocation == execution.callLocation) ||
                (callId.isNotBlank() && selectedSubagent.callId == callId && selectedSubagent.invocationId == execution.invocationId))
        SubagentCallCard(
            execution = execution,
            liveSteps = liveSteps,
            sessionRunning = canHavePendingWork,
            selected = isSelected,
            onClick = { onOpenSubagent(execution) },
        )
    }

    if (allProminent && nestedTodos == null) {
        Column(
            modifier = Modifier.fillMaxWidth(),
            verticalArrangement = Arrangement.spacedBy(SpacingXs),
        ) {
            item.steps.filterIsInstance<ActivityStep.ToolCall>().forEach { step ->
                val answered = parseAnsweredAskUser(step.execution)
                if (answered != null) {
                    AskUserAnsweredCard(view = answered)
                } else {
                    RenderSubagent(step.execution)
                }
            }
            item.trailingUsage?.let { usage ->
                AssistantMessageTools(copyableText = "", usage = usage)
            }
        }
        return
    }

    val expanded = expandedSections[item.key] == true
    val summary = remember(item.steps, canHavePendingWork) {
        summarizeActivity(item.steps, running = canHavePendingWork)
    }
    val isActive = summary.activeTitle != null || isTailActive
    val primaryText = when {
        summary.activeTitle != null -> summary.activeTitle
        isTailActive -> "正在处理…"
        item.steps.isEmpty() -> "执行过程 · 任务清单"
        summary.description.isNotEmpty() -> summary.description
        else -> "执行过程"
    }
    val secondaryCount = if (isActive && summary.toolCallCount > 1) {
        "共 ${summary.toolCallCount} 步"
    } else {
        null
    }
    val railColor = Border.copy(alpha = 0.85f)

    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(10.dp))
                .background(CardVariant.copy(alpha = if (expanded) 0.92f else 0.62f))
                .border(
                    width = 1.dp,
                    color = Border.copy(alpha = if (expanded) 0.9f else 0.55f),
                    shape = RoundedCornerShape(10.dp),
                )
                .clickable { expandedSections[item.key] = !expanded }
                .padding(horizontal = 10.dp, vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            if (isActive) {
                LoadingSpinner(
                    modifier = Modifier.size(13.dp),
                    color = Primary,
                    strokeWidth = 1.6.dp,
                )
            } else {
                Icon(
                    imageVector = Icons.Default.Check,
                    contentDescription = null,
                    tint = Color(0xFF2F8A69),
                    modifier = Modifier.size(14.dp),
                )
            }
            Text(
                text = primaryText,
                style = ChatMetaTextStyle.copy(
                    fontWeight = if (isActive) FontWeight.Medium else FontWeight.Normal,
                ),
                color = if (isActive) TextPrimary else TextMuted,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            if (secondaryCount != null) {
                Text(
                    text = secondaryCount,
                    style = MaterialTheme.typography.labelSmall,
                    color = TextSubtle,
                    maxLines = 1,
                )
            }
            if (summary.stopped > 0) {
                Text(
                    text = "${summary.stopped} 停止",
                    style = MaterialTheme.typography.labelSmall,
                    color = Color(0xFFB45309),
                    maxLines = 1,
                )
            }
            Icon(
                imageVector = if (expanded) Icons.Default.KeyboardArrowDown else Icons.AutoMirrored.Filled.KeyboardArrowRight,
                contentDescription = if (expanded) "收起执行过程" else "展开执行过程",
                tint = TextSubtle,
                modifier = Modifier.size(16.dp),
            )
        }

        if (!expanded) {
            // 折叠时仍保留所有子代理卡片（含失败/中断态）与已回答的问答卡片，避免关键异常被隐藏。
            item.steps.forEach { step ->
                if (step is ActivityStep.ToolCall) {
                    val toolName = step.execution.call?.name ?: step.execution.result?.name
                    val answered = parseAnsweredAskUser(step.execution)
                    if (answered != null) {
                        AskUserAnsweredCard(view = answered)
                    } else if (isSubagentToolName(toolName)) {
                        RenderSubagent(step.execution)
                    }
                }
            }
        } else {
            val recentStepLimit = 5
            val showAllKey = "${item.key}:all"
            val showAllSteps = item.steps.size <= recentStepLimit + 1 || expandedSections[showAllKey] == true
            val hiddenStepCount = if (showAllSteps) 0 else item.steps.size - recentStepLimit
            val visibleSteps = if (showAllSteps) item.steps else item.steps.takeLast(recentStepLimit)
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 10.dp)
                    .drawBehind {
                        drawLine(
                            color = railColor,
                            start = Offset(0f, 4.dp.toPx()),
                            end = Offset(0f, size.height - 4.dp.toPx()),
                            strokeWidth = 1.5.dp.toPx(),
                        )
                    }
                    .padding(start = 10.dp, top = 2.dp, bottom = 2.dp),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                if (hiddenStepCount > 0) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(6.dp))
                            .background(CardVariant.copy(alpha = 0.6f))
                            .clickable { expandedSections[showAllKey] = true }
                            .padding(horizontal = 8.dp, vertical = 5.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Text(
                            text = "展开更早 $hiddenStepCount 步（共 ${item.steps.size} 步）",
                            style = MaterialTheme.typography.labelSmall.copy(fontWeight = FontWeight.Medium),
                            color = Primary,
                        )
                        Icon(
                            imageVector = Icons.Default.KeyboardArrowDown,
                            contentDescription = "展开更早步骤",
                            tint = Primary,
                            modifier = Modifier.size(14.dp),
                        )
                    }
                }
                visibleSteps.forEach { step ->
                    when (step) {
                        is ActivityStep.Thinking -> {
                            CompactThinkingStepRow(
                                step = step,
                                expanded = expandedSections[step.key] == true,
                                onToggle = {
                                    expandedSections[step.key] = !(expandedSections[step.key] == true)
                                },
                            )
                        }
                        is ActivityStep.HostedTool -> {
                            HostedToolStatusPart(step.part)
                        }
                        is ActivityStep.ToolCall -> {
                            val toolName = step.execution.call?.name ?: step.execution.result?.name
                            val answered = parseAnsweredAskUser(step.execution)
                            if (isSubagentToolName(toolName)) {
                                RenderSubagent(step.execution)
                            } else if (answered != null) {
                                AskUserAnsweredCard(view = answered)
                            } else {
                                CompactToolCallStepRow(
                                    execution = step.execution,
                                    running = canHavePendingWork,
                                    expanded = expandedSections[step.key] == true,
                                    onToggle = {
                                        expandedSections[step.key] = !(expandedSections[step.key] == true)
                                    },
                                )
                            }
                        }
                    }
                }
                nestedTodos?.invoke()
            }
        }

        item.trailingUsage?.let { usage ->
            AssistantMessageTools(copyableText = "", usage = usage)
        }
    }
}

@Composable
internal fun ThinkingGroupItem(
    item: AgentTimelineItem.ThinkingGroup,
    sessionRunning: Boolean,
    expanded: Boolean,
    onToggle: () -> Unit,
) {
    val streaming = sessionRunning && item.isTailGroup && item.thoughts.any { it.streaming }
    val totalChars = remember(item.thoughts) {
        item.thoughts.sumOf { it.text?.length ?: 0 }
    }
    val label = when {
        streaming -> "思考中"
        item.thoughts.size > 1 -> "已完成思考 · ${item.thoughts.size} 段"
        totalChars > 0 -> "已完成思考 · $totalChars 字"
        else -> "已完成思考"
    }
    val railColor = Primary.copy(alpha = 0.28f)

    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(10.dp))
                .background(CardVariant.copy(alpha = if (expanded) 0.92f else 0.55f))
                .border(
                    width = 1.dp,
                    color = Border.copy(alpha = if (expanded) 0.85f else 0.5f),
                    shape = RoundedCornerShape(10.dp),
                )
                .clickable(onClick = onToggle)
                .padding(horizontal = 10.dp, vertical = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Icon(
                imageVector = Icons.Default.AutoAwesome,
                contentDescription = null,
                tint = if (streaming) Primary else TextSubtle,
                modifier = Modifier.size(13.dp),
            )
            Text(
                text = label,
                style = ChatMetaTextStyle,
                color = if (streaming) TextPrimary else TextSubtle,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            if (streaming) {
                LiveDot()
            }
            Icon(
                imageVector = if (expanded) Icons.Default.KeyboardArrowDown else Icons.AutoMirrored.Filled.KeyboardArrowRight,
                contentDescription = if (expanded) "收起思考过程" else "展开思考过程",
                tint = TextSubtle,
                modifier = Modifier.size(16.dp),
            )
        }
        if (expanded) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 10.dp)
                    .drawBehind {
                        drawLine(
                            color = railColor,
                            start = Offset(0f, 4.dp.toPx()),
                            end = Offset(0f, size.height - 4.dp.toPx()),
                            strokeWidth = 2.dp.toPx(),
                        )
                    }
                    .padding(start = 10.dp, top = 2.dp, bottom = 4.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                item.thoughts.forEach { thought ->
                    Text(
                        text = thought.text?.takeIf { it.isNotBlank() }
                            ?: if (thought.streaming) "正在分析…" else "已完成思考，模型未返回可展示的文本。",
                        style = ChatMetaTextStyle,
                        color = TextMuted,
                    )
                }
            }
        }
        item.trailingUsage?.let { usage ->
            AssistantMessageTools(copyableText = "", usage = usage)
        }
    }
}

@Composable
private fun UserMessageFile(
    name: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Row(
        modifier = modifier
            .widthIn(max = 312.dp)
            .clip(RoundedCornerShape(14.dp))
            .background(PrimaryContainer)
            .clickable(onClick = onClick)
            .padding(horizontal = 12.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Icon(Icons.Outlined.AttachFile, contentDescription = null, tint = Primary, modifier = Modifier.size(17.dp))
        Text(
            text = name,
            style = MaterialTheme.typography.labelMedium,
            color = Primary,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

@Composable
private fun UserMessageImage(
    url: String,
    activeTarget: TukaTarget,
    sessionId: String?,
    contentDescription: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Box(
        modifier = modifier
            .width(260.dp)
            .height(240.dp)
            .clip(RoundedCornerShape(14.dp))
            .background(MaterialTheme.colorScheme.surfaceVariant)
            .border(
                width = 1.dp,
                color = MaterialTheme.colorScheme.outlineVariant,
                shape = RoundedCornerShape(14.dp),
            )
            .clickable(onClick = onClick),
    ) {
        StableUrlImage(
            url = url,
            activeTarget = activeTarget,
            sessionId = sessionId,
            thumbnailWidth = 640,
            contentDescription = "$contentDescription，点击放大查看",
            modifier = Modifier.fillMaxSize(),
        )
    }

}

private data class DisplayedViewerFrame(
    val cacheKey: String,
    val drawable: Drawable,
    val aspectRatio: Float,
)

private fun viewerDrawableAspectRatio(drawable: Drawable, dim: ImageDimension?): Float {
    if (drawable.intrinsicWidth > 0 && drawable.intrinsicHeight > 0) {
        return drawable.intrinsicWidth.toFloat() / drawable.intrinsicHeight
    }
    if (dim != null && dim.width > 0 && dim.height > 0) {
        return dim.width.toFloat() / dim.height
    }
    return 1f
}

@Composable
private fun rememberViewerDrawablePainter(drawable: Drawable): Painter = remember(drawable) {
    val bitmap = (drawable as? BitmapDrawable)?.bitmap?.takeIf { !it.isRecycled }
    if (bitmap != null) {
        BitmapPainter(bitmap.asImageBitmap())
    } else {
        object : Painter() {
            override val intrinsicSize: ComposeSize
                get() = if (drawable.intrinsicWidth > 0 && drawable.intrinsicHeight > 0) {
                    ComposeSize(drawable.intrinsicWidth.toFloat(), drawable.intrinsicHeight.toFloat())
                } else {
                    ComposeSize.Unspecified
                }

            override fun DrawScope.onDraw() {
                drawIntoCanvas { canvas ->
                    drawable.setBounds(0, 0, size.width.toInt().coerceAtLeast(1), size.height.toInt().coerceAtLeast(1))
                    drawable.draw(canvas.nativeCanvas)
                }
            }
        }
    }
}

@OptIn(ExperimentalComposeUiApi::class)
@Composable
private fun FullscreenImageViewer(
    images: List<ViewerImage>,
    initialIndex: Int,
    activeTarget: TukaTarget,
    sessionId: String?,
    imageDimensions: Map<String, ImageDimension>,
    onDismiss: () -> Unit,
) {
    if (images.isEmpty()) return
    val context = LocalContext.current
    var imageIndex by remember(images, initialIndex) {
        mutableStateOf(initialIndex.coerceIn(0, images.lastIndex))
    }
    var scale by remember { mutableFloatStateOf(1f) }
    var offset by remember { mutableStateOf(Offset.Zero) }
    var swipeDistance by remember(imageIndex) { mutableFloatStateOf(0f) }
    val image = images[imageIndex]
    val dim = imageDimensions[image.url]
    val thumbnailWidth = AgentImageProxy.lightboxThumbnailWidth(dim)
    val resolved = remember(image.url, activeTarget.id, activeTarget.baseUrl, sessionId, thumbnailWidth) {
        AgentImageProxy.resolve(
            rawSource = image.url,
            target = activeTarget,
            sessionId = sessionId,
            thumbnailWidth = thumbnailWidth,
        )
    }

    var lastDisplayed by remember(images, activeTarget.id) {
        mutableStateOf<DisplayedViewerFrame?>(null)
    }
    var asyncLoadedFrame by remember(images, activeTarget.id) {
        mutableStateOf<DisplayedViewerFrame?>(null)
    }
    var failedCacheKey by remember(images, activeTarget.id) {
        mutableStateOf<String?>(null)
    }

    val memoryHitFrame = remember(resolved?.cacheKey, dim) {
        resolved?.let { asset ->
            AgentImageProxy.peekMemoryCachedDrawable(context, asset.cacheKey)?.let { drawable ->
                DisplayedViewerFrame(
                    cacheKey = asset.cacheKey,
                    drawable = drawable,
                    aspectRatio = viewerDrawableAspectRatio(drawable, dim),
                )
            }
        }
    }
    val thumbFallbackFrame = remember(resolved?.cacheKey, thumbnailWidth, dim, memoryHitFrame) {
        if (memoryHitFrame != null || resolved == null || thumbnailWidth != null) {
            null
        } else {
            AgentImageProxy.findCachedThumbnailDrawable(
                context = context,
                rawSource = image.url,
                target = activeTarget,
                sessionId = sessionId,
            )?.let { drawable ->
                DisplayedViewerFrame(
                    cacheKey = resolved.cacheKey,
                    drawable = drawable,
                    aspectRatio = viewerDrawableAspectRatio(drawable, dim),
                )
            }
        }
    }

    LaunchedEffect(resolved?.cacheKey, activeTarget.id, sessionId, thumbnailWidth) {
        val asset = resolved ?: return@LaunchedEffect
        if (memoryHitFrame != null) {
            if (failedCacheKey == asset.cacheKey) failedCacheKey = null
            lastDisplayed = memoryHitFrame
            return@LaunchedEffect
        }
        if (asyncLoadedFrame?.cacheKey == asset.cacheKey) {
            if (failedCacheKey == asset.cacheKey) failedCacheKey = null
            lastDisplayed = asyncLoadedFrame
            return@LaunchedEffect
        }
        AgentImageProxy.originalPrewarm(asset.cacheKey)?.join()
        val postPrewarmHit = AgentImageProxy.peekMemoryCachedDrawable(context, asset.cacheKey)
        if (postPrewarmHit != null) {
            val frame = DisplayedViewerFrame(
                cacheKey = asset.cacheKey,
                drawable = postPrewarmHit,
                aspectRatio = viewerDrawableAspectRatio(postPrewarmHit, dim),
            )
            if (failedCacheKey == asset.cacheKey) failedCacheKey = null
            asyncLoadedFrame = frame
            lastDisplayed = frame
            return@LaunchedEffect
        }
        val request = AgentImageProxy.buildLightboxImageRequest(context, asset, thumbnailWidth)
        when (val result = context.imageLoader.execute(request)) {
            is SuccessResult -> {
                val frame = DisplayedViewerFrame(
                    cacheKey = asset.cacheKey,
                    drawable = result.drawable,
                    aspectRatio = viewerDrawableAspectRatio(result.drawable, dim),
                )
                if (failedCacheKey == asset.cacheKey) failedCacheKey = null
                asyncLoadedFrame = frame
                lastDisplayed = frame
            }
            is ErrorResult -> {
                failedCacheKey = asset.cacheKey
            }
        }
    }

    val currentFrame = when {
        resolved == null -> null
        memoryHitFrame != null -> memoryHitFrame
        asyncLoadedFrame?.cacheKey == resolved.cacheKey -> asyncLoadedFrame
        else -> null
    }
    val currentReady = currentFrame != null
    val currentFailed = resolved == null || failedCacheKey == resolved.cacheKey
    val activeFrame = when {
        currentFailed -> null
        currentFrame != null -> currentFrame
        thumbFallbackFrame != null -> thumbFallbackFrame
        else -> lastDisplayed
    }
    val isShowingTarget = currentFrame != null || (!currentFailed && thumbFallbackFrame != null)

    LaunchedEffect(imageIndex, currentReady, currentFailed, activeTarget.id, sessionId) {
        if (!currentReady && !currentFailed) return@LaunchedEffect
        for (neighborIndex in AgentImageProxy.lightboxNeighborIndices(imageIndex, images.size)) {
            val neighbor = images[neighborIndex]
            AgentImageProxy.prewarmLightboxImage(
                context = context,
                rawSource = neighbor.url,
                target = activeTarget,
                sessionId = sessionId,
                dim = imageDimensions[neighbor.url],
            )
        }
    }

    val swipeThreshold = with(LocalDensity.current) { 72.dp.toPx() }

    LaunchedEffect(imageIndex) {
        scale = 1f
        offset = Offset.Zero
    }

    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(
            usePlatformDefaultWidth = false,
            decorFitsSystemWindows = false,
        ),
    ) {
        FullScreenDialogWindow()
        Box(
            modifier = Modifier
                .fillMaxSize()
                .background(Color.Black)
                .semantics { testTagsAsResourceId = true }
                .testTag("agent.image-viewer"),
        ) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .pointerInput(imageIndex, images.size) {
                        detectTransformGestures { _, pan, zoom, _ ->
                            val nextScale = (scale * zoom).coerceIn(1f, 5f)
                            if (
                                scale <= 1f &&
                                nextScale <= 1f &&
                                abs(zoom - 1f) < 0.01f &&
                                abs(pan.x) > abs(pan.y)
                            ) {
                                swipeDistance += pan.x
                                when {
                                    swipeDistance <= -swipeThreshold && imageIndex < images.lastIndex -> {
                                        imageIndex += 1
                                        scale = 1f
                                        offset = Offset.Zero
                                        swipeDistance = 0f
                                    }
                                    swipeDistance >= swipeThreshold && imageIndex > 0 -> {
                                        imageIndex -= 1
                                        scale = 1f
                                        offset = Offset.Zero
                                        swipeDistance = 0f
                                    }
                                }
                            } else {
                                swipeDistance = 0f
                                scale = nextScale
                                offset = if (nextScale > 1f) offset + pan else Offset.Zero
                            }
                        }
                    }
                    .testTag("agent.image-viewer.backdrop"),
            ) {
                BoxWithConstraints(
                    modifier = Modifier.fillMaxSize(),
                    contentAlignment = Alignment.Center,
                ) {
                    val availableAspectRatio = maxWidth.value / maxHeight.value.coerceAtLeast(1f)
                    if (currentFailed) {
                        Text(
                            text = if (resolved == null) "图片地址无效" else "图片加载失败",
                            style = MaterialTheme.typography.labelMedium,
                            color = Color.White.copy(alpha = 0.8f),
                        )
                    } else if (activeFrame != null) {
                        val frameAspectRatio = activeFrame.aspectRatio.takeIf { it.isFinite() && it > 0f } ?: 1f
                        val fittedImageModifier = if (frameAspectRatio >= availableAspectRatio) {
                            Modifier
                                .fillMaxWidth()
                                .aspectRatio(frameAspectRatio)
                        } else {
                            Modifier
                                .fillMaxHeight()
                                .aspectRatio(frameAspectRatio)
                        }
                        val activeScale = if (isShowingTarget) scale else 1f
                        val activeOffset = if (isShowingTarget) offset else Offset.Zero
                        Image(
                            painter = rememberViewerDrawablePainter(activeFrame.drawable),
                            contentDescription = image.contentDescription,
                            contentScale = ContentScale.Fit,
                            modifier = fittedImageModifier
                                .graphicsLayer(
                                    scaleX = activeScale,
                                    scaleY = activeScale,
                                    translationX = activeOffset.x,
                                    translationY = activeOffset.y,
                                )
                                .testTag("agent.image-viewer.image"),
                        )
                    }

                    if (!currentReady && !currentFailed) {
                        key(resolved?.cacheKey) {
                            if (activeFrame != null) {
                                Box(
                                    modifier = Modifier
                                        .align(Alignment.BottomEnd)
                                        .navigationBarsPadding()
                                        .padding(20.dp),
                                ) {
                                    DelayedAgentImageSpinner()
                                }
                            } else {
                                DelayedAgentImageSpinner()
                            }
                        }
                    }
                }
            }

            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .statusBarsPadding()
                    .height(56.dp)
                    .align(Alignment.TopCenter),
            ) {
                IconButton(
                    onClick = onDismiss,
                    modifier = Modifier
                        .align(Alignment.CenterStart)
                        .testTag("agent.image-viewer.close"),
                ) {
                    Icon(
                        imageVector = Icons.Default.Close,
                        contentDescription = "关闭大图",
                        tint = Color.White,
                    )
                }
                Text(
                    text = "${imageIndex + 1}/${images.size}",
                    color = Color.White,
                    style = MaterialTheme.typography.titleMedium,
                    modifier = Modifier
                        .align(Alignment.Center)
                        .testTag("agent.image-viewer.index"),
                )
            }
        }
    }
}

@Composable
private fun HostedToolStatusPart(part: AgentPart) {
    val succeeded = agentHostedToolStatusSucceeded(part.status)
    val failed = agentHostedToolStatusFailed(part.status)
    val terminal = agentHostedToolStatusTerminal(part.status)
    val toolIcon = when (agentHostedToolKind(part.name)) {
        HostedToolKind.WebSearch, HostedToolKind.XSearch, HostedToolKind.ImageSearch -> Icons.Default.Search
        HostedToolKind.ImageUnderstanding, HostedToolKind.XVideoUnderstanding -> Icons.Default.Image
        HostedToolKind.FileSearch -> Icons.Default.FolderOpen
        HostedToolKind.CodeInterpreter -> Icons.Default.Code
        HostedToolKind.ImageGeneration -> Icons.Default.Image
        HostedToolKind.ComputerUse -> Icons.Default.Computer
        HostedToolKind.Mcp -> Icons.Default.Hub
        HostedToolKind.Shell -> Icons.Default.Terminal
        HostedToolKind.ApplyPatch -> Icons.Default.Edit
        HostedToolKind.Other -> Icons.Default.Build
    }
    val accent = when {
        succeeded -> Color(0xFF4F8060)
        failed -> Danger
        else -> Primary
    }
    Row(
        modifier = Modifier.padding(vertical = 2.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(7.dp),
    ) {
        Icon(
            imageVector = when {
                succeeded -> Icons.Default.Check
                failed -> Icons.Default.Close
                else -> toolIcon
            },
            contentDescription = null,
            tint = accent,
            modifier = Modifier.size(16.dp),
        )
        Text(
            text = agentHostedToolStatusLabel(part.name, part.status),
            style = ChatMetaTextStyle,
            color = TextSubtle,
        )
        if (!terminal) {
            LoadingSpinner(
                modifier = Modifier.size(12.dp),
                color = accent,
                strokeWidth = 1.5.dp,
            )
        }
    }
}

@Composable
internal fun CompactionStatusItem(
    item: AgentTimelineItem.Compaction,
    sessionRunning: Boolean,
    expanded: Boolean,
    onToggle: () -> Unit,
) {
    val part = item.part
    val normalizedStatus = part.status?.trim()?.lowercase().orEmpty().ifEmpty { "completed" }
    val isCompacting = normalizedStatus == "compacting" && sessionRunning
    val isStopped = normalizedStatus == "compacting" && !sessionRunning
    val isFailed = normalizedStatus == "failed"
    val summary = part.text?.trim().orEmpty()
    val canExpand = summary.isNotEmpty()
    val detail = remember(part.result) { formatCompactionDetail(part) }

    val isIdle = remember(part.result) { isIdleCompaction(part) }
    val isManual = remember(part.result) { isManualCompaction(part) }

    val baseLabel = when {
        isCompacting -> "正在压缩上下文…"
        isStopped -> "上下文压缩已停止"
        isFailed && isManual -> "手动压缩上下文失败"
        isFailed -> "上下文压缩失败，继续使用完整上下文"
        isIdle -> "空闲时已压缩上下文"
        isManual -> "已手动压缩上下文"
        else -> "已压缩上下文"
    }
    val fullLabel = if (detail != null) "$baseLabel · $detail" else baseLabel

    val accent = when {
        isCompacting -> Primary
        isFailed -> Danger
        isStopped -> TextSubtle
        else -> Color(0xFF4F8060)
    }
    val pillBg = when {
        isCompacting -> Primary.copy(alpha = 0.08f)
        isFailed -> Danger.copy(alpha = 0.08f)
        else -> Card
    }
    val pillBorder = when {
        isCompacting -> Primary.copy(alpha = 0.28f)
        isFailed -> Danger.copy(alpha = 0.28f)
        else -> Border
    }

    Column(
        modifier = Modifier.fillMaxWidth(),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Box(
                modifier = Modifier
                    .weight(1f)
                    .height(1.dp)
                    .background(Border),
            )
            Row(
                modifier = Modifier
                    .clip(CircleShape)
                    .background(pillBg)
                    .border(1.dp, pillBorder, CircleShape)
                    .let { if (canExpand) it.clickable(onClick = onToggle) else it }
                    .padding(horizontal = 10.dp, vertical = 5.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                when {
                    isCompacting -> LoadingSpinner(
                        modifier = Modifier.size(12.dp),
                        color = accent,
                        strokeWidth = 1.5.dp,
                    )
                    isFailed -> Icon(
                        imageVector = Icons.Default.WarningAmber,
                        contentDescription = null,
                        tint = accent,
                        modifier = Modifier.size(14.dp),
                    )
                    isStopped -> Icon(
                        imageVector = Icons.Default.Close,
                        contentDescription = null,
                        tint = accent,
                        modifier = Modifier.size(14.dp),
                    )
                    else -> Icon(
                        imageVector = Icons.Default.Check,
                        contentDescription = null,
                        tint = accent,
                        modifier = Modifier.size(14.dp),
                    )
                }
                Text(
                    text = fullLabel,
                    style = ChatMetaTextStyle,
                    color = if (isCompacting || isFailed) accent else TextSubtle,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                if (canExpand) {
                    Icon(
                        imageVector = if (expanded) {
                            Icons.Default.KeyboardArrowDown
                        } else {
                            Icons.AutoMirrored.Filled.KeyboardArrowRight
                        },
                        contentDescription = if (expanded) "收起摘要" else "展开摘要",
                        tint = TextSubtle,
                        modifier = Modifier.size(14.dp),
                    )
                }
            }
            Box(
                modifier = Modifier
                    .weight(1f)
                    .height(1.dp)
                    .background(Border),
            )
        }
        if (expanded && canExpand) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(10.dp))
                    .background(Card)
                    .border(1.dp, Border, RoundedCornerShape(10.dp))
                    .padding(horizontal = 12.dp, vertical = 10.dp),
            ) {
                SelectionContainer {
                    Text(
                        text = summary,
                        style = ChatMetaTextStyle,
                        color = TextSubtle,
                    )
                }
            }
        }
    }
}

@Composable
private fun CompactThinkingStepRow(
    step: ActivityStep.Thinking,
    expanded: Boolean,
    onToggle: () -> Unit,
) {
    val charCount = step.text?.length ?: 0
    val preview = remember(step.text, expanded) {
        if (expanded) "" else thinkingPreviewLine(step.text, maxChars = 48)
    }
    val prefixLabel = when {
        step.streaming -> "思考中"
        preview.isNotEmpty() -> "思考"
        charCount > 0 -> "思考过程 · $charCount 字"
        else -> "思考过程"
    }
    Column(modifier = Modifier.fillMaxWidth()) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(6.dp))
                .clickable(onClick = onToggle)
                .padding(horizontal = 4.dp, vertical = 3.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp),
        ) {
            Icon(
                imageVector = Icons.Default.AutoAwesome,
                contentDescription = null,
                tint = if (step.streaming) Primary else TextSubtle,
                modifier = Modifier.size(12.dp),
            )
            Text(
                text = prefixLabel,
                style = MaterialTheme.typography.labelSmall.copy(
                    fontWeight = if (step.streaming) FontWeight.Medium else FontWeight.Normal,
                ),
                color = if (step.streaming) TextPrimary else TextSubtle,
                maxLines = 1,
            )
            if (preview.isNotEmpty()) {
                Text(
                    text = preview,
                    style = MaterialTheme.typography.labelSmall,
                    color = TextSubtle,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                if (charCount > 0) {
                    Text(
                        text = "$charCount 字",
                        style = MaterialTheme.typography.labelSmall,
                        color = TextSubtle.copy(alpha = 0.8f),
                        maxLines = 1,
                    )
                }
            } else {
                Spacer(modifier = Modifier.weight(1f))
            }
            if (step.streaming) {
                LiveDot()
            }
            Icon(
                imageVector = if (expanded) Icons.Default.KeyboardArrowDown else Icons.AutoMirrored.Filled.KeyboardArrowRight,
                contentDescription = if (expanded) "收起" else "展开",
                tint = TextSubtle,
                modifier = Modifier.size(14.dp),
            )
        }
        if (expanded) {
            Text(
                text = step.text?.takeIf { it.isNotBlank() }
                    ?: if (step.streaming) "正在分析…" else "已完成思考，模型未返回可展示的文本。",
                style = ChatMetaTextStyle,
                color = TextMuted,
                modifier = Modifier.padding(start = 17.dp, top = 2.dp, end = 4.dp, bottom = 4.dp),
            )
        }
    }
}

/** 工具参数/结果展开后最多显示的行数，超出滚动查看。 */
private const val TOOL_DETAIL_MAX_LINES = 8

@OptIn(ExperimentalComposeUiApi::class)
@Composable
internal fun CompactToolCallStepRow(
    execution: ToolExecution,
    running: Boolean,
    expanded: Boolean,
    onToggle: () -> Unit,
) {
    val rawName = execution.call?.name ?: execution.result?.name ?: "工具"
    val taskId = backgroundTaskId(execution.result?.result)
    val taskLabel = taskId?.let { LocalTaskLabels.current[it] ?: "已提交后台" }
    val openBackgroundTask = LocalOpenBackgroundTask.current
    val openForegroundShell = LocalOpenForegroundShell.current
    val isShellTool = rawName == "shell" || rawName == "bash" || rawName == "bash_session"
    val canOpenBackgroundOutput = taskId != null && isShellTool && openBackgroundTask != null
    val canOpenForegroundOutput = taskId == null && isShellTool && openForegroundShell != null &&
        !execution.invocationId.isNullOrBlank() &&
        !(execution.call?.callId ?: execution.result?.callId).isNullOrBlank()
    val label = activityToolLabel(rawName, execution) + (taskId?.let { " · $taskLabel ${it.take(6)}" } ?: "")
    val preview = remember(execution.call?.args, execution.result) { toolCallPreview(execution, maxChars = 64) }
    val completed = execution.result != null
    val interrupted = remember(execution.result) { toolExecutionIsInterrupted(execution) }
    val hasError = remember(execution.result) { toolExecutionHasError(execution) }
    val outcomeUnknown = remember(execution.result) { toolExecutionOutcomeUnknown(execution) }
    val hasWarnings = remember(execution.result, hasError) { !hasError && toolExecutionHasWarnings(execution) }
    val inProgress = !completed && running

    Column(modifier = Modifier.fillMaxWidth()) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(6.dp))
                .clickable(onClick = onToggle)
                .padding(horizontal = 4.dp, vertical = 3.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(5.dp),
        ) {
            when {
                taskId != null -> Icon(Icons.Default.Build, taskLabel, Modifier.size(13.dp), tint = Primary)
                inProgress -> LoadingSpinner(
                    modifier = Modifier.size(12.dp),
                    color = Primary,
                    strokeWidth = 1.5.dp,
                )
                outcomeUnknown -> Icon(
                    imageVector = Icons.Default.WarningAmber,
                    contentDescription = "结果未知",
                    tint = Color(0xFFB45309),
                    modifier = Modifier.size(13.dp),
                )
                hasError -> Icon(
                    imageVector = Icons.Default.Close,
                    contentDescription = "执行失败",
                    tint = Danger,
                    modifier = Modifier.size(13.dp),
                )
                hasWarnings -> Icon(
                    imageVector = Icons.Default.WarningAmber,
                    contentDescription = "部分告警",
                    tint = Color(0xFFB45309),
                    modifier = Modifier.size(13.dp),
                )
                interrupted || !completed -> Icon(
                    imageVector = Icons.Default.Build,
                    contentDescription = "已停止",
                    tint = Color(0xFFB45309),
                    modifier = Modifier.size(12.dp),
                )
                else -> Icon(
                    imageVector = Icons.Default.Check,
                    contentDescription = "已完成",
                    tint = Color(0xFF2F8A69),
                    modifier = Modifier.size(13.dp),
                )
            }
            Text(
                text = label,
                style = MaterialTheme.typography.labelSmall.copy(fontWeight = FontWeight.Medium),
                color = TextMuted,
                maxLines = 1,
            )
            if (preview.isNotEmpty()) {
                Text(
                    text = preview,
                    style = MaterialTheme.typography.labelSmall.copy(
                        fontFamily = FontFamily.Monospace,
                        fontWeight = if (outcomeUnknown) FontWeight.Medium else FontWeight.Normal,
                    ),
                    color = if (outcomeUnknown) Color(0xFFB45309) else TextSubtle,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
            } else {
                Spacer(modifier = Modifier.weight(1f))
            }
            if (hasWarnings) {
                Text(
                    text = "部分告警",
                    style = MaterialTheme.typography.labelSmall,
                    color = Color(0xFFB45309),
                    maxLines = 1,
                )
            }
            if (canOpenBackgroundOutput) {
                Text(
                    text = "输出",
                    style = MaterialTheme.typography.labelSmall.copy(fontWeight = FontWeight.Medium),
                    color = Primary,
                    maxLines = 1,
                    modifier = Modifier
                        .clip(RoundedCornerShape(6.dp))
                        .background(PrimaryContainer.copy(alpha = 0.55f))
                        .semantics { testTagsAsResourceId = true }
                        .testTag("agent.tool.openBackgroundTask")
                        .clickable { openBackgroundTask?.invoke(taskId!!) }
                        .padding(horizontal = 6.dp, vertical = 2.dp),
                )
            } else if (canOpenForegroundOutput) {
                Text(
                    text = if (inProgress) "实时" else "终端",
                    style = MaterialTheme.typography.labelSmall.copy(fontWeight = FontWeight.Medium),
                    color = Primary,
                    maxLines = 1,
                    modifier = Modifier
                        .clip(RoundedCornerShape(6.dp))
                        .background(PrimaryContainer.copy(alpha = 0.55f))
                        .semantics { testTagsAsResourceId = true }
                        .testTag("agent.tool.openForegroundShell")
                        .clickable {
                            val argsObj = execution.call?.args as? kotlinx.serialization.json.JsonObject
                            val resObj = execution.result?.result as? kotlinx.serialization.json.JsonObject
                            val cmd = (argsObj?.get("command") as? kotlinx.serialization.json.JsonPrimitive)?.contentOrNull
                                ?: (argsObj?.get("cmd") as? kotlinx.serialization.json.JsonPrimitive)?.contentOrNull
                                ?: ""
                            val cwd = (argsObj?.get("working_directory") as? kotlinx.serialization.json.JsonPrimitive)?.contentOrNull ?: ""
                            val exitCode = (resObj?.get("exit_code") as? kotlinx.serialization.json.JsonPrimitive)?.intOrNull
                            val timedOut = (resObj?.get("timed_out") as? kotlinx.serialization.json.JsonPrimitive)?.booleanOrNull == true
                            val stdout = (resObj?.get("stdout") as? kotlinx.serialization.json.JsonPrimitive)?.contentOrNull ?: ""
                            val stderr = (resObj?.get("stderr") as? kotlinx.serialization.json.JsonPrimitive)?.contentOrNull ?: ""
                            openForegroundShell?.invoke(
                                ForegroundShellRequest(
                                    invocationId = execution.invocationId.orEmpty(),
                                    callId = (execution.call?.callId ?: execution.result?.callId).orEmpty(),
                                    command = cmd.trim(),
                                    workingDirectory = cwd.trim(),
                                    completed = completed,
                                    running = inProgress,
                                    exitCode = exitCode,
                                    timedOut = timedOut,
                                    stdout = stdout,
                                    stderr = stderr,
                                ),
                            )
                        }
                        .padding(horizontal = 6.dp, vertical = 2.dp),
                )
            }
            Icon(
                imageVector = if (expanded) Icons.Default.KeyboardArrowDown else Icons.AutoMirrored.Filled.KeyboardArrowRight,
                contentDescription = if (expanded) "收起工具详情" else "展开工具详情",
                tint = TextSubtle,
                modifier = Modifier.size(14.dp),
            )
        }
        if (expanded) {
            Column(
                modifier = Modifier.padding(start = 17.dp, top = 3.dp, bottom = 5.dp),
                verticalArrangement = Arrangement.spacedBy(SpacingXs),
            ) {
                val handled = SemanticToolDetailBody(execution = execution, running = inProgress)
                if (!handled) {
                    if (rawName != label && rawName != "read_artifact") {
                        Text(
                            text = rawName,
                            style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                            color = TextSubtle,
                        )
                    }
                    execution.call?.let { call ->
                        ToolDetailSection(label = "参数", content = formatStructured(call.args).ifBlank { "无参数" })
                    }
                    val resultText = execution.result?.let { result ->
                        formatStructured(result.result).ifBlank { "无可展示结果" }
                    } ?: if (inProgress) {
                        "等待工具返回…"
                    } else {
                        "未返回可展示结果"
                    }
                    ToolDetailSection(label = "结果", content = resultText)
                }
            }
        }
    }
}

@Composable
private fun ToolDetailSection(label: String, content: String) {
    val detailStyle = MaterialTheme.typography.bodySmall
    val maxDetailHeight = with(LocalDensity.current) {
        (detailStyle.lineHeight * TOOL_DETAIL_MAX_LINES).toDp()
    }
    Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
        Text(
            text = label,
            style = MaterialTheme.typography.labelSmall,
            color = TextSubtle,
        )
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(8.dp))
                .background(CardVariant)
                .heightIn(max = maxDetailHeight)
                .verticalScroll(rememberScrollState())
                .padding(SpacingSm),
        ) {
            Text(
                text = content,
                style = detailStyle,
                color = TextMuted,
            )
        }
    }
}

@Composable
private fun MessageCopyButton(copyableText: String, contentDescription: String) {
    val clipboard = LocalClipboardManager.current
    var copied by remember { mutableStateOf(false) }
    var copyFeedbackTrigger by remember { mutableStateOf(0) }
    LaunchedEffect(copyFeedbackTrigger) {
        if (copyFeedbackTrigger > 0) {
            delay(2_000)
            copied = false
        }
    }
    MessageActionButton(
        icon = if (copied) Icons.Default.Check else Icons.Default.ContentCopy,
        label = if (copied) "已复制" else "复制",
        contentDescription = if (copied) "已复制" else contentDescription,
        onClick = {
            clipboard.setText(AnnotatedString(copyableText))
            copied = true
            copyFeedbackTrigger += 1
        },
    )
}

@Composable
private fun MessageActionButton(
    icon: ImageVector,
    label: String,
    contentDescription: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Row(
        modifier = modifier
            .clip(RoundedCornerShape(8.dp))
            .clickable(onClick = onClick)
            .padding(horizontal = SpacingSm, vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(3.dp),
    ) {
        Icon(
            imageVector = icon,
            contentDescription = contentDescription,
            tint = TextSubtle,
            modifier = Modifier.size(14.dp),
        )
        Text(
            text = label,
            style = MaterialTheme.typography.labelSmall,
            color = TextSubtle,
            maxLines = 1,
            softWrap = false,
        )
    }
}

@Composable
internal fun AssistantMessageTools(
    copyableText: String,
    usage: ReplyUsage?,
) {
    val metrics = buildFormattedUsageMetrics(usage)
    if (copyableText.isEmpty() && metrics == null) return

    Row(
        modifier = Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(SpacingXs),
    ) {
        if (copyableText.isNotEmpty()) {
            MessageCopyButton(copyableText, contentDescription = "复制回复内容")
        }
        if (metrics != null) {
            UsageMetricsRow(
                metrics = metrics,
                modifier = Modifier
                    .weight(1f)
                    .wrapContentWidth(Alignment.End)
                    .padding(vertical = 3.dp),
            )
        }
    }
}

@Composable
private fun UsageMetricsRow(
    metrics: FormattedUsageMetrics,
    modifier: Modifier = Modifier,
) {
    val isDark = LocalStockColors.current.isDark
    val highlightCache = metrics.cacheHitPercent >= 50
    val badgeBg = if (highlightCache) {
        Success.copy(alpha = if (isDark) 0.16f else 0.11f)
    } else {
        CardVariant
    }
    val badgeColor = if (highlightCache) Success else TextSubtle
    val warningColor = if (isDark) Color(0xFFF59E0B) else Color(0xFFD97706)
    val warningBg = warningColor.copy(alpha = if (isDark) 0.16f else 0.11f)
    var showAnomalyDetails by remember(metrics.cacheAnomalies) { mutableStateOf(false) }
    var showCompatDetails by remember(metrics.compatibilityNotices) { mutableStateOf(false) }

    Column(
        modifier = modifier,
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Row(
            modifier = Modifier
                .testTag("agent.usage-stats")
                .semantics(mergeDescendants = true) {
                    contentDescription = metrics.summaryText
                },
            horizontalArrangement = Arrangement.spacedBy(SpacingXs),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            val labels = listOfNotNull(
                metrics.inputLabel,
                metrics.outputLabel,
                metrics.thinkingLabel,
                metrics.cacheTokensLabel,
            ).joinToString("\u2002")
            Text(
                text = labels,
                modifier = Modifier.weight(1f, fill = false),
                style = ChatUsageTextStyle,
                color = TextSubtle,
                maxLines = 1,
                softWrap = false,
                overflow = TextOverflow.Ellipsis,
            )
            Box(
                modifier = Modifier
                    .clip(RoundedCornerShape(999.dp))
                    .background(badgeBg)
                    .padding(horizontal = 6.dp, vertical = 1.dp),
            ) {
                Text(
                    text = metrics.cacheHitBadge,
                    style = ChatUsageBadgeTextStyle,
                    color = badgeColor,
                    maxLines = 1,
                    softWrap = false,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            if (metrics.cacheAnomalies.isNotEmpty()) {
                val badgeLabel = if (metrics.cacheAnomalies.size == 1) {
                    "⚠ 缓存异常"
                } else {
                    "⚠ 缓存异常·${metrics.cacheAnomalies.size}"
                }
                Box(
                    modifier = Modifier
                        .clip(RoundedCornerShape(999.dp))
                        .background(warningBg)
                        .border(0.5.dp, warningColor.copy(alpha = 0.4f), RoundedCornerShape(999.dp))
                        .clickable { showAnomalyDetails = !showAnomalyDetails }
                        .padding(horizontal = 6.dp, vertical = 1.dp),
                ) {
                    Text(
                        text = badgeLabel,
                        style = ChatUsageBadgeTextStyle,
                        color = warningColor,
                        maxLines = 1,
                        softWrap = false,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
            if (metrics.compatibilityNotices.isNotEmpty()) {
                val badgeLabel = if (metrics.compatibilityNotices.size == 1) {
                    "⚠ 参数已降级"
                } else {
                    "⚠ 参数已降级·${metrics.compatibilityNotices.size}"
                }
                Box(
                    modifier = Modifier
                        .clip(RoundedCornerShape(999.dp))
                        .background(warningBg)
                        .border(0.5.dp, warningColor.copy(alpha = 0.4f), RoundedCornerShape(999.dp))
                        .clickable { showCompatDetails = !showCompatDetails }
                        .padding(horizontal = 6.dp, vertical = 1.dp),
                ) {
                    Text(
                        text = badgeLabel,
                        style = ChatUsageBadgeTextStyle,
                        color = warningColor,
                        maxLines = 1,
                        softWrap = false,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
        if (showAnomalyDetails && metrics.cacheAnomalies.isNotEmpty()) {
            Text(
                text = metrics.cacheAnomalies.joinToString("；") { item ->
                    item.summary.ifBlank { item.code }
                },
                style = ChatUsageTextStyle,
                color = warningColor,
            )
        }
        if (showCompatDetails && metrics.compatibilityNotices.isNotEmpty()) {
            Text(
                text = metrics.compatibilityNotices.joinToString("；") { item ->
                    item.summary.ifBlank { item.code }
                },
                style = ChatUsageTextStyle,
                color = warningColor,
            )
        }
    }
}

@Composable
internal fun TypingIndicator() {
    val elapsedMillis = rememberContinuousElapsedMillis()
    Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
        repeat(3) { index ->
            Box(
                modifier = Modifier
                    .size(6.dp)
                    .graphicsLayer {
                        alpha = computePulseAlpha(
                            elapsedMillis = elapsedMillis.longValue,
                            durationMillis = 600,
                            delayMillis = index * 200,
                            minAlpha = 0.25f,
                            maxAlpha = 1f,
                        )
                    }
                    .background(TextSubtle, CircleShape),
            )
        }
    }
}

@Composable
private fun LiveDot() {
    val elapsedMillis = rememberContinuousElapsedMillis()
    Box(
        modifier = Modifier
            .size(6.dp)
            .graphicsLayer {
                alpha = computePulseAlpha(
                    elapsedMillis = elapsedMillis.longValue,
                    durationMillis = 700,
                    minAlpha = 0.3f,
                    maxAlpha = 1f,
                )
            }
            .background(Primary, CircleShape),
    )
}

@Composable
private fun RenameSessionDialog(
    session: ChatSession,
    onDismiss: () -> Unit,
    onConfirm: (String) -> Unit,
) {
    var title by remember(session.id) {
        mutableStateOf(session.title.ifBlank { EMPTY_SESSION_TITLE })
    }

    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("重命名会话") },
        text = {
            OutlinedTextField(
                value = title,
                onValueChange = { title = it },
                label = { Text("会话名称") },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
        },
        confirmButton = {
            TextButton(
                onClick = { onConfirm(title.trim()) },
                enabled = title.isNotBlank(),
            ) {
                Text("确定")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text("取消")
            }
        },
    )
}

private const val BOTTOM_ANCHOR_KEY = "agent-chat-bottom-anchor"

private val prettyJson = Json { prettyPrint = true }

/** 与 Web 端 formatStructured 对齐:结构化参数/结果 pretty-print,纯文本原样返回。 */
internal fun formatStructured(value: JsonElement?): String {
    if (value == null || value is JsonPrimitive && value.isString && value.content.isEmpty()) {
        return ""
    }
    if (value is JsonPrimitive && value.isString) {
        return value.content
    }
    return runCatching { prettyJson.encodeToString(JsonElement.serializer(), value) }
        .getOrElse { value.toString() }
}

internal fun formatCount(value: Int): String = when {
    value >= 1_000_000 -> {
        val divided = value / 1_000_000.0
        val text = String.format(java.util.Locale.US, "%.2f", divided).trimEnd('0').trimEnd('.')
        "${text}M"
    }
    value >= 1000 -> {
        val divided = value / 1000.0
        val text = if (divided == divided.toLong().toDouble()) {
            "${divided.toLong()}"
        } else {
            String.format(java.util.Locale.US, "%.1f", divided)
        }
        "${text}k"
    }
    else -> "$value"
}

internal data class FormattedUsageMetrics(
    val inputLabel: String,
    val outputLabel: String,
    val thinkingLabel: String?,
    val cacheTokensLabel: String,
    val cacheHitPercent: Int,
    val cacheHitBadge: String,
    val cacheAnomalies: List<AgentCacheAnomaly> = emptyList(),
    val compatibilityNotices: List<AgentCompatibilityNotice> = emptyList(),
    val summaryText: String,
)

/** 构建结构化 Token 明细，供紧凑展示与无障碍摘要共享单一数据源。 */
internal fun buildFormattedUsageMetrics(replyUsage: ReplyUsage?): FormattedUsageMetrics? {
    val usage = replyUsage?.reported ?: return null
    val anomalies = replyUsage.cacheAnomalies
    val notices = replyUsage.compatibilityNotices
    if (
        usage.inputTokens <= 0 &&
        usage.outputTokens <= 0 &&
        usage.thinkingTokens <= 0 &&
        usage.cachedTokens <= 0 &&
        anomalies.isEmpty() &&
        notices.isEmpty()
    ) return null
    val cacheHitPercent = if (replyUsage.cacheHitInputTokens > 0) {
        ((replyUsage.cacheHitCachedTokens * 100L + replyUsage.cacheHitInputTokens / 2) / replyUsage.cacheHitInputTokens)
            .coerceIn(0L, 100L)
            .toInt()
    } else {
        0
    }
    val inputLabel = "↑ ${formatCount(usage.inputTokens)}"
    val outputLabel = "↓ ${formatCount(usage.outputTokens)}"
    val thinkingLabel = if (usage.thinkingTokens > 0) "思考 ${formatCount(usage.thinkingTokens)}" else null
    val cacheTokensLabel = "缓存 ${formatCount(usage.cachedTokens)}"
    val suffix = if (replyUsage.cacheHitEstimated) " 预估" else ""
    val cacheHitBadge = "${cacheHitPercent}%$suffix"
    val summaryText = buildList {
        add(inputLabel)
        add(outputLabel)
        if (thinkingLabel != null) add(thinkingLabel)
        add("$cacheTokensLabel ($cacheHitBadge)")
        if (anomalies.isNotEmpty()) {
            add("⚠ 缓存异常：${anomalies.joinToString("；") { it.summary.ifBlank { it.code } }}")
        }
        if (notices.isNotEmpty()) {
            add("⚠ 参数已降级：${notices.joinToString("；") { it.summary.ifBlank { it.code } }}")
        }
    }.joinToString(" · ")
    return FormattedUsageMetrics(
        inputLabel = inputLabel,
        outputLabel = outputLabel,
        thinkingLabel = thinkingLabel,
        cacheTokensLabel = cacheTokensLabel,
        cacheHitPercent = cacheHitPercent,
        cacheHitBadge = cacheHitBadge,
        cacheAnomalies = anomalies,
        compatibilityNotices = notices,
        summaryText = summaryText,
    )
}

/** Token 明细：↑ 输入 · ↓ 输出 · 思考 · 缓存读取（命中率）。 */
internal fun formatUsageTokens(replyUsage: ReplyUsage?): String? =
    buildFormattedUsageMetrics(replyUsage)?.summaryText
