package com.arloor.tuka.feature.agent

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.automirrored.filled.Reply
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Edit
import androidx.compose.material.icons.filled.Pause
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.WarningAmber
import androidx.compose.material.icons.outlined.Forum
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.arloor.tuka.core.agent.RunSnapshot
import com.arloor.tuka.core.agent.SideChatListItem
import com.arloor.tuka.ui.Background
import com.arloor.tuka.ui.BannerTone
import com.arloor.tuka.ui.Border
import com.arloor.tuka.ui.Card
import com.arloor.tuka.ui.CardVariant
import com.arloor.tuka.ui.Danger
import com.arloor.tuka.ui.DangerBg
import com.arloor.tuka.ui.DangerBorder
import com.arloor.tuka.ui.LoadingSpinner
import com.arloor.tuka.ui.LoadingState
import com.arloor.tuka.ui.LocalStockColors
import com.arloor.tuka.ui.NoticeBanner
import com.arloor.tuka.ui.PageHorizontalPadding
import com.arloor.tuka.ui.Primary
import com.arloor.tuka.ui.PrimaryContainer
import com.arloor.tuka.ui.SpacingMd
import com.arloor.tuka.ui.SpacingSm
import com.arloor.tuka.ui.SpacingXs
import com.arloor.tuka.ui.Success
import com.arloor.tuka.ui.SyncExpandedBottomSheetOnHeightChange
import com.arloor.tuka.ui.TextMuted
import com.arloor.tuka.ui.TextPrimary
import com.arloor.tuka.ui.TextSubtle

private val WarningAmberLight = Color(0xFFB45309)
private val WarningAmberDark = Color(0xFFFBBF24)
private val WarningBgLight = Color(0xFFFEF3C7)
private val WarningBgDark = Color(0xFF3A2A10)

@Composable
private fun warningAccentColor(): Color = if (LocalStockColors.current.isDark) WarningAmberDark else WarningAmberLight

@Composable
private fun warningSurfaceColor(): Color = if (LocalStockColors.current.isDark) WarningBgDark else WarningBgLight

internal val AgentUiState.canCreateSideChat: Boolean
    get() = activeSessionId != null && sideParent == null && capabilities?.features?.let { it.sessionRunsV1 && it.sideChatsV1 } == true

internal fun formatPauseReason(reason: String): String = when (reason.trim()) {
    "" -> ""
    "manual" -> "手动暂停"
    "stopped" -> "已停止"
    "restart" -> "服务重启"
    "error", "failed" -> "运行出错"
    "blocked" -> "等待处理"
    "model_switch_context_exceeded" -> "上下文不足"
    "lease_expired" -> "权限已过期"
    else -> reason.trim()
}

internal fun formatQueueOrigin(origin: String): String = when (origin.trim()) {
    "client" -> "客户端"
    "feishu" -> "飞书"
    "weixin" -> "微信"
    "schedule" -> "定时任务"
    "" -> "未知来源"
    else -> origin.trim()
}

internal fun formatQueueErrorCode(code: String): String = when (code.trim()) {
    "" -> ""
    "model_switch_context_exceeded" -> "目标模型上下文不足"
    "lease_expired" -> "设备授权已过期"
    "delivery_unknown" -> "投递未确认"
    "interrupted" -> "运行中断"
    "needs_review" -> "需人工核对"
    else -> code.trim()
}

/**
 * 主对话顶栏右侧的侧聊入口胶囊：展示侧边会话数量与运行/未读态，点击呼出底部列表。
 */
@OptIn(ExperimentalComposeUiApi::class)
@Composable
internal fun SideChatTopBarPill(
    sides: List<SideChatListItem>,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val anyRunning = sides.any { it.running }
    val anyUnread = sides.any { it.unread }
    val highlighted = anyRunning || anyUnread
    val pillShape = RoundedCornerShape(999.dp)
    val bgColor = if (highlighted) PrimaryContainer.copy(alpha = 0.78f) else CardVariant
    val borderColor = if (highlighted) Primary.copy(alpha = 0.3f) else Border.copy(alpha = 0.75f)

    Row(
        modifier = modifier
            .heightIn(min = 34.dp)
            .clip(pillShape)
            .background(bgColor)
            .border(1.dp, borderColor, pillShape)
            .clickable(onClick = onClick)
            .testTag("agent.side.list")
            .semantics { testTagsAsResourceId = true }
            .padding(horizontal = 10.dp, vertical = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(5.dp),
    ) {
        if (anyRunning) {
            LoadingSpinner(
                modifier = Modifier.size(13.dp),
                color = Primary,
                strokeWidth = 1.8.dp,
            )
        } else {
            Icon(
                imageVector = Icons.Outlined.Forum,
                contentDescription = "侧边会话",
                tint = if (highlighted) Primary else TextMuted,
                modifier = Modifier.size(15.dp),
            )
        }
        Text(
            text = "侧聊",
            style = MaterialTheme.typography.labelMedium,
            color = if (highlighted) Primary else TextPrimary,
            fontWeight = FontWeight.Medium,
            maxLines = 1,
        )
        if (sides.isNotEmpty()) {
            Box(
                modifier = Modifier
                    .widthIn(min = 17.dp)
                    .clip(CircleShape)
                    .background(if (highlighted) Primary else TextSubtle.copy(alpha = 0.16f))
                    .padding(horizontal = 5.dp, vertical = 1.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = sides.size.toString(),
                    style = MaterialTheme.typography.labelSmall.copy(fontSize = 10.sp, lineHeight = 12.sp),
                    color = if (highlighted) MaterialTheme.colorScheme.onPrimary else TextMuted,
                    fontWeight = FontWeight.SemiBold,
                    maxLines = 1,
                )
            }
        }
    }
}

/**
 * 侧边会话专属顶栏：返回主对话箭头 + 侧聊徽标/真实标题 + 分叉轮次/主对话上下文 + 一键插入主对话。
 */
@OptIn(ExperimentalComposeUiApi::class)
@Composable
internal fun SideChatTopBar(
    title: String,
    forkTurnCount: Int,
    parentTitle: String?,
    targetName: String,
    onBack: () -> Unit,
    onInsertToMain: (() -> Unit)?,
    modifier: Modifier = Modifier,
) {
    Column(
        modifier = modifier
            .fillMaxWidth()
            .background(Background),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = SpacingXs, vertical = SpacingXs),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            IconButton(
                onClick = onBack,
                modifier = Modifier
                    .testTag("agent.side.back")
                    .semantics { testTagsAsResourceId = true },
            ) {
                Icon(
                    imageVector = Icons.AutoMirrored.Filled.ArrowBack,
                    contentDescription = "返回主对话",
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
                    Text(
                        text = "侧聊",
                        style = MaterialTheme.typography.labelSmall.copy(fontSize = 11.sp),
                        color = Primary,
                        fontWeight = FontWeight.Bold,
                        maxLines = 1,
                        modifier = Modifier
                            .clip(RoundedCornerShape(6.dp))
                            .background(PrimaryContainer)
                            .padding(horizontal = 6.dp, vertical = 2.dp),
                    )
                    Text(
                        text = title,
                        style = ChatTitleTextStyle,
                        color = TextPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f, fill = false),
                    )
                }
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    if (forkTurnCount > 0) {
                        Text(
                            text = "分叉自第 $forkTurnCount 轮",
                            style = MaterialTheme.typography.labelSmall.copy(fontSize = 11.sp),
                            color = TextMuted,
                            maxLines = 1,
                            modifier = Modifier
                                .clip(RoundedCornerShape(999.dp))
                                .background(CardVariant)
                                .padding(horizontal = 7.dp, vertical = 2.dp),
                        )
                    }
                    val subtitle = when {
                        !parentTitle.isNullOrBlank() && forkTurnCount > 0 -> parentTitle
                        !parentTitle.isNullOrBlank() -> "分叉自「$parentTitle」"
                        else -> targetName
                    }
                    Text(
                        text = subtitle,
                        style = ChatHeaderSubtitleTextStyle,
                        color = TextSubtle,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f, fill = false),
                    )
                }
            }
            if (onInsertToMain != null) {
                val pillShape = RoundedCornerShape(999.dp)
                Row(
                    modifier = Modifier
                        .padding(start = SpacingXs, end = SpacingXs)
                        .clip(pillShape)
                        .background(PrimaryContainer.copy(alpha = 0.72f))
                        .border(1.dp, Primary.copy(alpha = 0.25f), pillShape)
                        .clickable(onClick = onInsertToMain)
                        .testTag("agent.side.insertMain")
                        .semantics { testTagsAsResourceId = true }
                        .padding(horizontal = 10.dp, vertical = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Icon(
                        imageVector = Icons.AutoMirrored.Filled.Reply,
                        contentDescription = null,
                        tint = Primary,
                        modifier = Modifier.size(14.dp),
                    )
                    Text(
                        text = "插入主聊",
                        style = MaterialTheme.typography.labelMedium,
                        color = Primary,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                    )
                }
            }
        }
        HorizontalDivider(color = Border.copy(alpha = 0.65f))
    }
}

/**
 * 新建侧边会话草稿空态：与桌面端右侧工作台侧边会话空态对齐，不再错误展示主对话欢迎页与项目选择器。
 */
@Composable
internal fun SideChatEmptyState(
    parentTitle: String?,
    modifier: Modifier = Modifier,
) {
    Box(
        modifier = modifier
            .fillMaxSize()
            .padding(horizontal = 28.dp),
        contentAlignment = Alignment.Center,
    ) {
        Column(
            modifier = Modifier.widthIn(max = 312.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.Center,
        ) {
            Box(
                modifier = Modifier
                    .size(54.dp)
                    .clip(RoundedCornerShape(16.dp))
                    .background(PrimaryContainer.copy(alpha = 0.72f))
                    .border(1.dp, Primary.copy(alpha = 0.2f), RoundedCornerShape(16.dp)),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = Icons.Outlined.Forum,
                    contentDescription = null,
                    tint = Primary,
                    modifier = Modifier.size(26.dp),
                )
            }
            Spacer(modifier = Modifier.height(14.dp))
            Text(
                text = "侧边会话",
                style = MaterialTheme.typography.titleLarge,
                color = TextPrimary,
                fontWeight = FontWeight.SemiBold,
                textAlign = TextAlign.Center,
            )
            if (!parentTitle.isNullOrBlank()) {
                Spacer(modifier = Modifier.height(8.dp))
                Text(
                    text = "分叉自「$parentTitle」",
                    style = MaterialTheme.typography.labelMedium,
                    color = TextMuted,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier
                        .clip(RoundedCornerShape(999.dp))
                        .background(CardVariant)
                        .padding(horizontal = 12.dp, vertical = 5.dp),
                )
            }
            Spacer(modifier = Modifier.height(10.dp))
            Text(
                text = "已从主会话当前状态全量分叉，独立演化不污染主会话；发送首条消息时自动保存。",
                style = MaterialTheme.typography.bodySmall,
                color = TextMuted,
                textAlign = TextAlign.Center,
                lineHeight = 20.sp,
            )
        }
    }
}

/**
 * 侧边会话列表底部抽屉：替代原 AlertDialog，提供清晰卡片层级、状态标签、重命名与删除二次确认。
 */
@OptIn(ExperimentalMaterial3Api::class, ExperimentalComposeUiApi::class)
@Composable
internal fun SideChatListSheet(
    parentSessionId: String,
    sides: List<SideChatListItem>,
    loading: Boolean,
    onDismiss: () -> Unit,
    onSideAction: (action: String, id: String, title: String) -> Unit,
) {
    var selected by remember(parentSessionId) { mutableStateOf<SideChatListItem?>(null) }
    var deleting by remember { mutableStateOf(false) }
    var titleDraft by remember { mutableStateOf("") }

    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    var contentHeightPx by remember { mutableIntStateOf(0) }
    SyncExpandedBottomSheetOnHeightChange(
        sheetState = sheetState,
        contentHeightPx = contentHeightPx,
        onUnexpectedHidden = onDismiss,
    )

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = Card,
        contentWindowInsets = { WindowInsets.statusBars },
        modifier = Modifier
            .semantics { testTagsAsResourceId = true }
            .testTag("agent.side.sheet"),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .onSizeChanged { contentHeightPx = it.height }
                .navigationBarsPadding(),
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 20.dp, end = 16.dp, bottom = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Column(
                    modifier = Modifier.weight(1f),
                    verticalArrangement = Arrangement.spacedBy(2.dp),
                ) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text(
                            text = "侧边会话",
                            style = MaterialTheme.typography.titleMedium,
                            color = TextPrimary,
                            fontWeight = FontWeight.SemiBold,
                        )
                        if (sides.isNotEmpty()) {
                            Box(
                                modifier = Modifier
                                    .clip(RoundedCornerShape(999.dp))
                                    .background(PrimaryContainer.copy(alpha = 0.8f))
                                    .padding(horizontal = 7.dp, vertical = 2.dp),
                            ) {
                                Text(
                                    text = sides.size.toString(),
                                    style = MaterialTheme.typography.labelSmall,
                                    color = Primary,
                                    fontWeight = FontWeight.SemiBold,
                                )
                            }
                        }
                    }
                    Text(
                        text = "从当前主会话分叉，独立讨论不打断主线",
                        style = MaterialTheme.typography.bodySmall,
                        color = TextSubtle,
                    )
                }
                Button(
                    onClick = {
                        onDismiss()
                        onSideAction("new", parentSessionId, "")
                    },
                    shape = RoundedCornerShape(999.dp),
                    contentPadding = PaddingValues(horizontal = 14.dp, vertical = 8.dp),
                    modifier = Modifier
                        .testTag("agent.side.new")
                        .semantics { testTagsAsResourceId = true },
                ) {
                    Icon(
                        imageVector = Icons.Default.Add,
                        contentDescription = null,
                        modifier = Modifier.size(16.dp),
                    )
                    Spacer(modifier = Modifier.width(4.dp))
                    Text(
                        text = "新建侧聊",
                        style = MaterialTheme.typography.labelLarge,
                    )
                }
            }

            HorizontalDivider(color = Border.copy(alpha = 0.65f))

            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(max = 420.dp)
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = 16.dp, vertical = 14.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                when {
                    loading && sides.isEmpty() -> {
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(vertical = 28.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            LoadingState("正在加载侧边会话…")
                        }
                    }
                    sides.isEmpty() -> {
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(16.dp))
                                .background(CardVariant.copy(alpha = 0.55f))
                                .border(1.dp, Border.copy(alpha = 0.65f), RoundedCornerShape(16.dp))
                                .padding(horizontal = 20.dp, vertical = 26.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Icon(
                                imageVector = Icons.Outlined.Forum,
                                contentDescription = null,
                                tint = TextSubtle,
                                modifier = Modifier.size(28.dp),
                            )
                            Text(
                                text = "还没有侧边会话",
                                style = MaterialTheme.typography.bodyMedium,
                                color = TextPrimary,
                                fontWeight = FontWeight.Medium,
                            )
                            Text(
                                text = "点右上角「新建侧聊」，基于当前主对话上下文随时提问。",
                                style = MaterialTheme.typography.bodySmall,
                                color = TextSubtle,
                                textAlign = TextAlign.Center,
                            )
                        }
                    }
                    else -> {
                        sides.forEach { item ->
                            SideChatListRow(
                                item = item,
                                onOpen = {
                                    onDismiss()
                                    onSideAction("open", item.id, "")
                                },
                                onRename = {
                                    selected = item
                                    titleDraft = item.title
                                    deleting = false
                                },
                                onDelete = {
                                    selected = item
                                    deleting = true
                                },
                            )
                        }
                    }
                }
            }
            Spacer(modifier = Modifier.height(6.dp))
        }
    }

    selected?.let { item ->
        AlertDialog(
            onDismissRequest = { selected = null },
            containerColor = Card,
            shape = RoundedCornerShape(20.dp),
            title = {
                Text(
                    text = if (deleting) "删除侧边会话？" else "重命名侧边会话",
                    style = MaterialTheme.typography.titleMedium,
                    fontWeight = FontWeight.SemiBold,
                    color = TextPrimary,
                )
            },
            text = {
                if (deleting) {
                    val body = if (item.queueDepth > 0) {
                        "「${item.title.ifBlank { "侧边会话" }}」将被永久删除，同时清除 ${item.queueDepth} 条待发消息。"
                    } else {
                        "「${item.title.ifBlank { "侧边会话" }}」及其中的对话记录将被永久删除，不影响主对话。"
                    }
                    Text(
                        text = body,
                        style = MaterialTheme.typography.bodyMedium,
                        color = TextMuted,
                    )
                } else {
                    OutlinedTextField(
                        value = titleDraft,
                        onValueChange = { titleDraft = it },
                        label = { Text("标题") },
                        singleLine = true,
                        shape = RoundedCornerShape(12.dp),
                        modifier = Modifier
                            .fillMaxWidth()
                            .testTag("agent.side.title")
                            .semantics { testTagsAsResourceId = true },
                    )
                }
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        onSideAction(if (deleting) "delete" else "rename", item.id, titleDraft.trim())
                        selected = null
                    },
                    enabled = deleting || titleDraft.isNotBlank(),
                    modifier = Modifier
                        .testTag("agent.side.confirm")
                        .semantics { testTagsAsResourceId = true },
                ) {
                    Text(
                        text = if (deleting) "删除" else "保存",
                        color = if (deleting) Danger else Primary,
                        fontWeight = FontWeight.SemiBold,
                    )
                }
            },
            dismissButton = {
                TextButton(onClick = { selected = null }) {
                    Text("取消", color = TextMuted)
                }
            },
        )
    }
}

@OptIn(ExperimentalComposeUiApi::class, ExperimentalLayoutApi::class)
@Composable
private fun SideChatListRow(
    item: SideChatListItem,
    onOpen: () -> Unit,
    onRename: () -> Unit,
    onDelete: () -> Unit,
) {
    val highlighted = item.running || item.unread
    val cardShape = RoundedCornerShape(14.dp)
    val bgColor = if (highlighted) PrimaryContainer.copy(alpha = 0.34f) else CardVariant.copy(alpha = 0.52f)
    val borderColor = if (highlighted) Primary.copy(alpha = 0.28f) else Border.copy(alpha = 0.72f)
    val pauseLabel = formatPauseReason(item.pauseReason)

    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clip(cardShape)
            .background(bgColor)
            .border(1.dp, borderColor, cardShape)
            .padding(start = 12.dp, end = 6.dp, top = 10.dp, bottom = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Row(
            modifier = Modifier
                .weight(1f)
                .clip(RoundedCornerShape(10.dp))
                .clickable(onClick = onOpen)
                .testTag("agent.side.${item.id}.open")
                .semantics { testTagsAsResourceId = true }
                .padding(vertical = 2.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Box(
                modifier = Modifier
                    .size(34.dp)
                    .clip(RoundedCornerShape(10.dp))
                    .background(if (highlighted) PrimaryContainer else Card)
                    .border(
                        width = 1.dp,
                        color = if (highlighted) Primary.copy(alpha = 0.22f) else Border.copy(alpha = 0.7f),
                        shape = RoundedCornerShape(10.dp),
                    ),
                contentAlignment = Alignment.Center,
            ) {
                if (item.running) {
                    LoadingSpinner(
                        modifier = Modifier.size(16.dp),
                        color = Primary,
                        strokeWidth = 2.dp,
                    )
                } else {
                    Icon(
                        imageVector = Icons.Outlined.Forum,
                        contentDescription = null,
                        tint = if (item.unread) Primary else TextSubtle,
                        modifier = Modifier.size(17.dp),
                    )
                }
            }
            Column(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    if (item.unread) {
                        Box(
                            modifier = Modifier
                                .size(7.dp)
                                .clip(CircleShape)
                                .background(Primary),
                        )
                    }
                    Text(
                        text = item.title.ifBlank { "侧边会话" },
                        style = MaterialTheme.typography.bodyMedium,
                        color = TextPrimary,
                        fontWeight = if (highlighted) FontWeight.SemiBold else FontWeight.Medium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                FlowRow(
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    if (item.running) {
                        SideChatMetaPill(
                            text = "运行中",
                            containerColor = PrimaryContainer,
                            contentColor = Primary,
                        )
                    }
                    if (item.queueDepth > 0) {
                        val paused = pauseLabel.isNotEmpty()
                        val queueText = if (paused) "待发 ${item.queueDepth} · $pauseLabel" else "待发 ${item.queueDepth}"
                        SideChatMetaPill(
                            text = queueText,
                            containerColor = if (paused) warningSurfaceColor() else Card,
                            contentColor = if (paused) warningAccentColor() else TextMuted,
                        )
                    }
                    if (item.forkTurnCount > 0) {
                        Text(
                            text = "分叉自第 ${item.forkTurnCount} 轮",
                            style = MaterialTheme.typography.labelSmall,
                            color = TextSubtle,
                            modifier = Modifier.padding(vertical = 2.dp),
                        )
                    }
                    if (!item.running && item.queueDepth == 0 && item.forkTurnCount == 0) {
                        Text(
                            text = "点击继续对话",
                            style = MaterialTheme.typography.labelSmall,
                            color = TextSubtle,
                            modifier = Modifier.padding(vertical = 2.dp),
                        )
                    }
                }
            }
        }
        IconButton(
            onClick = onRename,
            modifier = Modifier
                .size(34.dp)
                .testTag("agent.side.${item.id}.rename")
                .semantics { testTagsAsResourceId = true },
        ) {
            Icon(
                imageVector = Icons.Default.Edit,
                contentDescription = "重命名 ${item.title}",
                tint = TextMuted,
                modifier = Modifier.size(17.dp),
            )
        }
        IconButton(
            onClick = onDelete,
            modifier = Modifier
                .size(34.dp)
                .testTag("agent.side.${item.id}.delete")
                .semantics { testTagsAsResourceId = true },
        ) {
            Icon(
                imageVector = Icons.Default.Delete,
                contentDescription = "删除 ${item.title}",
                tint = Danger.copy(alpha = 0.85f),
                modifier = Modifier.size(17.dp),
            )
        }
    }
}

@Composable
private fun SideChatMetaPill(
    text: String,
    containerColor: Color,
    contentColor: Color,
) {
    Text(
        text = text,
        style = MaterialTheme.typography.labelSmall.copy(fontSize = 11.sp),
        color = contentColor,
        fontWeight = FontWeight.Medium,
        maxLines = 1,
        modifier = Modifier
            .clip(RoundedCornerShape(6.dp))
            .background(containerColor)
            .padding(horizontal = 6.dp, vertical = 2.dp),
    )
}

@OptIn(ExperimentalComposeUiApi::class, ExperimentalLayoutApi::class, ExperimentalMaterial3Api::class)
@Composable
internal fun SessionControls(
    ui: AgentUiState,
    side: (String, String, String) -> Unit,
    action: (String, String?) -> Unit,
    showSideNavigation: Boolean = true,
) {
    val parent = ui.sideParent
    val sid = ui.activeSessionId
    var showSideSheet by remember(sid) { mutableStateOf(false) }
    var showPendingSheet by remember(ui.activeTarget.id) { mutableStateOf(false) }
    val snap = ui.runSnapshot

    snap?.lastRunError?.let { error ->
        val message = when (error.code) {
            "delivery_unknown" -> "原渠道投递未确认，请先核对历史记录，不会自动重发。"
            "interrupted", "needs_review" -> "上次运行中断，请核对历史记录和已执行的操作。"
            else -> "上次运行未完成 · ${formatQueueErrorCode(error.code)}"
        }
        NoticeBanner(
            text = message,
            tone = BannerTone.Error,
            modifier = Modifier.padding(horizontal = PageHorizontalPadding, vertical = SpacingXs),
        )
    }

    if (ui.uncreatedSessions.isNotEmpty()) {
        val warnColor = warningAccentColor()
        val warnBg = warningSurfaceColor()
        val bannerShape = RoundedCornerShape(12.dp)
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = PageHorizontalPadding, vertical = SpacingXs)
                .clip(bannerShape)
                .background(warnBg)
                .border(1.dp, warnColor.copy(alpha = 0.3f), bannerShape)
                .clickable { showPendingSheet = true }
                .testTag("agent.queue.pending")
                .semantics { testTagsAsResourceId = true }
                .padding(horizontal = 12.dp, vertical = 9.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Icon(
                imageVector = Icons.Default.WarningAmber,
                contentDescription = null,
                tint = warnColor,
                modifier = Modifier.size(16.dp),
            )
            Text(
                text = "未建会话 · ${ui.uncreatedSessions.size} 条待核对",
                style = MaterialTheme.typography.labelLarge,
                color = warnColor,
                fontWeight = FontWeight.Medium,
                modifier = Modifier.weight(1f),
            )
            Icon(
                imageVector = Icons.AutoMirrored.Filled.KeyboardArrowRight,
                contentDescription = "查看待核对会话",
                tint = warnColor,
                modifier = Modifier.size(18.dp),
            )
        }
        if (showPendingSheet) {
            UncreatedSessionsSheet(
                sessions = ui.uncreatedSessions,
                onDismiss = { showPendingSheet = false },
                onAction = action,
            )
        }
    }

    if (snap != null && snap.queue.isNotEmpty()) {
        val head = snap.queue.first()
        val rejected = head.takeIf { it.state == "blocked" && it.errorCode == "model_switch_context_exceeded" }
        val isBlocked = head.state == "blocked"
        val isNeedsReview = head.state == "needs_review"
        val isEditing = head.state == "editing"
        val isPaused = snap.pauseReason.isNotEmpty()
        val warnColor = warningAccentColor()
        val cardShape = RoundedCornerShape(12.dp)
        val borderColor = when {
            isBlocked -> DangerBorder
            isPaused || isNeedsReview -> warnColor.copy(alpha = 0.35f)
            else -> Primary.copy(alpha = 0.22f)
        }
        val bgColor = when {
            isBlocked -> DangerBg.copy(alpha = 0.55f)
            isPaused || isNeedsReview -> warningSurfaceColor().copy(alpha = 0.65f)
            else -> Card
        }
        val statusDotColor = when {
            isBlocked -> Danger
            isPaused || isNeedsReview -> warnColor
            isEditing -> Primary
            else -> Success
        }
        val statusLabel = when {
            rejected != null -> "首条受阻 · 上下文不足"
            isBlocked -> "队列受阻 · ${formatQueueErrorCode(head.errorCode).ifBlank { "待处理" }}"
            isNeedsReview -> "首条消息需人工核对"
            isEditing -> "队列项编辑中"
            isPaused -> "队列已暂停 · ${formatPauseReason(snap.pauseReason)}"
            else -> "队列自动续发中"
        }

        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = PageHorizontalPadding, vertical = SpacingXs)
                .clip(cardShape)
                .background(bgColor)
                .border(1.dp, borderColor, cardShape)
                .padding(horizontal = 12.dp, vertical = 8.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            if (rejected != null) {
                Text(
                    text = "${rejected.input?.chatModel?.id ?: "跟随设置"} 上下文不足 · 原模型 ${rejected.previousModel}",
                    style = MaterialTheme.typography.labelSmall,
                    color = Danger,
                )
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Box(
                    modifier = Modifier
                        .size(7.dp)
                        .clip(CircleShape)
                        .background(statusDotColor),
                )
                Text(
                    text = statusLabel,
                    style = MaterialTheme.typography.labelMedium,
                    color = TextPrimary,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                FlowRow(
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    if (snap.active?.canSteer == true && head.origin == "client" && head.state == "queued" &&
                        head.input?.mode != "plan" && head.input?.images.isNullOrEmpty() && head.input?.files.isNullOrEmpty()
                    ) {
                        QueueActionChip(
                            label = "实时引导",
                            emphasized = true,
                            testTag = "agent.queue.${head.itemId}.steer",
                            onClick = { action("convert_to_steer", head.itemId) },
                        )
                    } else if (snap.active == null && head.state == "queued" && snap.pauseReason.isNotEmpty()) {
                        QueueActionChip(
                            label = "仅发送此条",
                            emphasized = false,
                            testTag = "agent.queue.${head.itemId}.now",
                            onClick = { action("send_now", head.itemId) },
                        )
                    }
                    when (head.state) {
                        "blocked" -> {
                            if (rejected != null) {
                                QueueActionChip(
                                    label = "改回原模型",
                                    emphasized = true,
                                    testTag = "agent.queue.${head.itemId}.previous",
                                    onClick = { action("retry_previous_model", head.itemId) },
                                )
                            }
                            if (head.errorCode == "lease_expired") {
                                QueueActionChip(
                                    label = "以当前设备权限接管",
                                    emphasized = true,
                                    onClick = { action("take_over", head.itemId) },
                                )
                            } else {
                                QueueActionChip(
                                    label = "重试",
                                    emphasized = rejected == null,
                                    onClick = { action("retry_blocked", head.itemId) },
                                )
                            }
                        }
                        "needs_review" -> {
                            QueueActionChip(
                                label = "已核对，放弃重发",
                                emphasized = true,
                                onClick = { action("resolve_review", head.itemId) },
                            )
                        }
                        "editing" -> Unit
                        else -> if (snap.pauseReason.isNotEmpty()) {
                            QueueActionChip(
                                label = "继续发送",
                                emphasized = true,
                                leadingIcon = Icons.Default.PlayArrow,
                                testTag = "agent.queue.resume",
                                onClick = { action("resume", null) },
                            )
                        } else {
                            QueueActionChip(
                                label = "暂停队列",
                                emphasized = false,
                                leadingIcon = Icons.Default.Pause,
                                testTag = "agent.queue.pause",
                                onClick = { action("pause", null) },
                            )
                        }
                    }
                }
            }
        }
    }

    if (showSideNavigation) {
        if (parent != null) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = PageHorizontalPadding, vertical = SpacingXs),
                horizontalArrangement = Arrangement.End,
            ) {
                QueueActionChip(
                    label = "返回主聊",
                    emphasized = false,
                    leadingIcon = Icons.AutoMirrored.Filled.ArrowBack,
                    testTag = "agent.side.back",
                    onClick = { side("back", parent, "") },
                )
            }
        } else if (sid != null && ui.canCreateSideChat) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = PageHorizontalPadding, vertical = SpacingXs),
                horizontalArrangement = Arrangement.End,
            ) {
                SideChatTopBarPill(
                    sides = ui.sides,
                    onClick = {
                        side("list", sid, "")
                        showSideSheet = true
                    },
                )
            }
        }
    }

    if (showSideSheet && sid != null) {
        SideChatListSheet(
            parentSessionId = sid,
            sides = ui.sides,
            loading = ui.sidesLoading,
            onDismiss = { showSideSheet = false },
            onSideAction = side,
        )
    }
}

@OptIn(ExperimentalComposeUiApi::class)
@Composable
private fun QueueActionChip(
    label: String,
    emphasized: Boolean,
    leadingIcon: androidx.compose.ui.graphics.vector.ImageVector? = null,
    testTag: String? = null,
    onClick: () -> Unit,
) {
    val shape = RoundedCornerShape(999.dp)
    val bgColor = if (emphasized) Primary else Card
    val textColor = if (emphasized) MaterialTheme.colorScheme.onPrimary else TextPrimary
    val borderColor = if (emphasized) Color.Transparent else Border

    Row(
        modifier = Modifier
            .clip(shape)
            .background(bgColor)
            .then(if (emphasized) Modifier else Modifier.border(1.dp, borderColor, shape))
            .clickable(onClick = onClick)
            .then(if (testTag != null) Modifier.testTag(testTag).semantics { testTagsAsResourceId = true } else Modifier)
            .padding(horizontal = 10.dp, vertical = 5.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(3.dp),
    ) {
        if (leadingIcon != null) {
            Icon(
                imageVector = leadingIcon,
                contentDescription = null,
                tint = textColor,
                modifier = Modifier.size(13.dp),
            )
        }
        Text(
            text = label,
            style = MaterialTheme.typography.labelSmall,
            color = textColor,
            fontWeight = FontWeight.SemiBold,
            maxLines = 1,
        )
    }
}

@OptIn(ExperimentalMaterial3Api::class, ExperimentalComposeUiApi::class, ExperimentalLayoutApi::class)
@Composable
private fun UncreatedSessionsSheet(
    sessions: List<RunSnapshot>,
    onDismiss: () -> Unit,
    onAction: (String, String?) -> Unit,
) {
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    var contentHeightPx by remember { mutableIntStateOf(0) }
    SyncExpandedBottomSheetOnHeightChange(
        sheetState = sheetState,
        contentHeightPx = contentHeightPx,
        onUnexpectedHidden = onDismiss,
    )

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = Card,
        contentWindowInsets = { WindowInsets.statusBars },
        modifier = Modifier.semantics { testTagsAsResourceId = true },
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .onSizeChanged { contentHeightPx = it.height }
                .navigationBarsPadding(),
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 20.dp, end = 12.dp, bottom = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "尚未建成的会话",
                        style = MaterialTheme.typography.titleMedium,
                        color = TextPrimary,
                        fontWeight = FontWeight.SemiBold,
                    )
                    Text(
                        text = "以下首轮提交尚未完成落库，请逐条确认恢复或移除",
                        style = MaterialTheme.typography.bodySmall,
                        color = TextSubtle,
                    )
                }
                TextButton(onClick = onDismiss) {
                    Text("关闭", fontWeight = FontWeight.SemiBold)
                }
            }
            HorizontalDivider(color = Border.copy(alpha = 0.65f))
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .heightIn(max = 400.dp)
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = 16.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                sessions.forEach { pending ->
                    val item = pending.queue.firstOrNull() ?: return@forEach
                    val cardShape = RoundedCornerShape(14.dp)
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(cardShape)
                            .background(CardVariant.copy(alpha = 0.55f))
                            .border(1.dp, Border.copy(alpha = 0.7f), cardShape)
                            .padding(12.dp),
                        verticalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        FlowRow(
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                            verticalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            SideChatMetaPill(
                                text = formatQueueOrigin(item.origin),
                                containerColor = PrimaryContainer.copy(alpha = 0.7f),
                                contentColor = Primary,
                            )
                            val pause = formatPauseReason(pending.pauseReason)
                            if (pause.isNotEmpty()) {
                                SideChatMetaPill(
                                    text = pause,
                                    containerColor = warningSurfaceColor(),
                                    contentColor = warningAccentColor(),
                                )
                            }
                            val err = formatQueueErrorCode(item.errorCode)
                            if (err.isNotEmpty()) {
                                SideChatMetaPill(
                                    text = err,
                                    containerColor = DangerBg,
                                    contentColor = Danger,
                                )
                            }
                        }
                        Text(
                            text = item.input?.message?.ifBlank { "（仅包含附件）" } ?: "（需核对已提交内容）",
                            style = MaterialTheme.typography.bodyMedium,
                            color = TextPrimary,
                            maxLines = 3,
                            overflow = TextOverflow.Ellipsis,
                        )
                        FlowRow(
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                            verticalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            when (item.state) {
                                "queued" -> QueueActionChip(
                                    label = "恢复",
                                    emphasized = true,
                                    onClick = { onAction("resume", item.itemId) },
                                )
                                "blocked" -> if (item.errorCode == "lease_expired") {
                                    QueueActionChip(
                                        label = "以当前设备权限接管",
                                        emphasized = true,
                                        onClick = { onAction("take_over", item.itemId) },
                                    )
                                } else {
                                    QueueActionChip(
                                        label = "重试",
                                        emphasized = true,
                                        onClick = { onAction("retry_blocked", item.itemId) },
                                    )
                                }
                                "needs_review" -> QueueActionChip(
                                    label = "已核对，不重发",
                                    emphasized = true,
                                    onClick = { onAction("resolve_review", item.itemId) },
                                )
                            }
                            if (item.state in setOf("queued", "blocked")) {
                                Button(
                                    onClick = { onAction("remove", item.itemId) },
                                    colors = ButtonDefaults.buttonColors(
                                        containerColor = DangerBg,
                                        contentColor = Danger,
                                    ),
                                    shape = RoundedCornerShape(999.dp),
                                    contentPadding = PaddingValues(horizontal = 12.dp, vertical = 4.dp),
                                    modifier = Modifier.height(28.dp),
                                ) {
                                    Text("移除", style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.SemiBold)
                                }
                            }
                        }
                    }
                }
            }
            Spacer(modifier = Modifier.height(8.dp))
        }
    }
}
