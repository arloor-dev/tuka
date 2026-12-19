package com.anonymous.stocknative.nativeapp.feature.agent

import androidx.compose.foundation.BorderStroke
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
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Edit
import androidx.compose.material.icons.filled.Language
import androidx.compose.material.icons.filled.Link
import androidx.compose.material.icons.filled.Lock
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SheetValue
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.anonymous.stocknative.nativeapp.core.agent.TukaCapabilitiesResponse
import com.anonymous.stocknative.nativeapp.core.agent.TukaConnectionState
import com.anonymous.stocknative.nativeapp.core.agent.TukaTarget
import com.anonymous.stocknative.nativeapp.core.agent.TukaTargetHealth
import com.anonymous.stocknative.nativeapp.core.agent.normalizeTukaBaseUrl
import com.anonymous.stocknative.nativeapp.core.agent.parseRelayEndpointInfo
import com.anonymous.stocknative.nativeapp.core.agent.parseTukaConnectUri
import com.anonymous.stocknative.nativeapp.core.agent.tukaTargetHealthKey
import com.anonymous.stocknative.nativeapp.ui.BannerTone
import com.anonymous.stocknative.nativeapp.ui.Border
import com.anonymous.stocknative.nativeapp.ui.Card
import com.anonymous.stocknative.nativeapp.ui.Danger
import com.anonymous.stocknative.nativeapp.ui.LoadingSpinner
import com.anonymous.stocknative.nativeapp.ui.NoticeBanner
import com.anonymous.stocknative.nativeapp.ui.Primary
import com.anonymous.stocknative.nativeapp.ui.PrimaryContainer
import com.anonymous.stocknative.nativeapp.ui.SpacingLg
import com.anonymous.stocknative.nativeapp.ui.SpacingMd
import com.anonymous.stocknative.nativeapp.ui.SpacingSm
import com.anonymous.stocknative.nativeapp.ui.SpacingXs
import com.anonymous.stocknative.nativeapp.ui.Success
import com.anonymous.stocknative.nativeapp.ui.SyncExpandedBottomSheetOnHeightChange
import com.anonymous.stocknative.nativeapp.ui.TextMuted
import com.anonymous.stocknative.nativeapp.ui.TextPrimary
import com.anonymous.stocknative.nativeapp.ui.TextSubtle
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch

@OptIn(ExperimentalMaterial3Api::class, ExperimentalComposeUiApi::class, ExperimentalLayoutApi::class)
@Composable
fun TukaTargetManagerSheet(
    targets: List<TukaTarget>,
    activeTargetId: String,
    healthByTargetId: Map<String, TukaTargetHealth> = emptyMap(),
    onRefreshHealth: () -> Unit = {},
    onCancelRefreshHealth: () -> Unit = {},
    onSelectTarget: (String) -> Unit,
    onSaveTarget: (id: String?, name: String, baseUrl: String, token: String) -> Result<TukaTarget>,
    onDeleteTarget: (String) -> Unit,
    onTestTarget: suspend (baseUrl: String, token: String) -> Result<TukaCapabilitiesResponse>,
    onDismiss: () -> Unit,
) {
    var editingTarget by remember { mutableStateOf<TukaTarget?>(null) }
    var editorOpen by remember { mutableStateOf(false) }
    var deleteConfirmTarget by remember { mutableStateOf<TukaTarget?>(null) }
    val latestOnCancelRefreshHealth by rememberUpdatedState(onCancelRefreshHealth)

    DisposableEffect(Unit) {
        onDispose {
            latestOnCancelRefreshHealth()
        }
    }

    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    var contentHeightPx by remember { mutableIntStateOf(0) }
    SyncExpandedBottomSheetOnHeightChange(
        sheetState = sheetState,
        contentHeightPx = contentHeightPx,
        onUnexpectedHidden = onDismiss,
    )

    val targetIdsSignature = remember(targets) { targets.joinToString(",") { tukaTargetHealthKey(it) } }
    // 等底部弹窗完成首帧展开后再触发并发探活，避免打开动画期间状态切换引起高度抖动或锚点异常。
    LaunchedEffect(targetIdsSignature, sheetState) {
        snapshotFlow { sheetState.currentValue }.first { it != SheetValue.Hidden }
        onRefreshHealth()
    }

    val anyChecking = targets.any { target ->
        val health = healthByTargetId[target.id]?.takeIf { it.targetKey == tukaTargetHealthKey(target) }
        health?.state == TukaConnectionState.CHECKING
    }

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = Card,
        contentWindowInsets = { WindowInsets.statusBars },
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .onSizeChanged { contentHeightPx = it.height }
                .navigationBarsPadding()
                .imePadding()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = SpacingLg)
                .semantics { testTagsAsResourceId = true }
                .testTag("tuka.targets.sheet"),
            verticalArrangement = Arrangement.spacedBy(SpacingMd),
        ) {
            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(SpacingXs),
                ) {
                    Text(
                        text = "Tuka 连接目标",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold,
                        color = TextPrimary,
                        modifier = Modifier.weight(1f),
                    )
                    IconButton(
                        onClick = onRefreshHealth,
                        enabled = !anyChecking,
                        modifier = Modifier.testTag("tuka.target.refreshHealth"),
                    ) {
                        if (anyChecking) {
                            LoadingSpinner(
                                modifier = Modifier.size(16.dp),
                                strokeWidth = 2.dp,
                                color = Primary,
                            )
                        } else {
                            Icon(
                                imageVector = Icons.Default.Refresh,
                                contentDescription = "刷新目标状态",
                                tint = TextMuted,
                                modifier = Modifier.size(20.dp),
                            )
                        }
                    }
                    OutlinedButton(
                        onClick = {
                            editingTarget = null
                            editorOpen = true
                        },
                        contentPadding = PaddingValues(horizontal = SpacingMd, vertical = 6.dp),
                        modifier = Modifier.testTag("tuka.target.add"),
                    ) {
                        Icon(Icons.Default.Add, contentDescription = null, modifier = Modifier.size(16.dp))
                        Spacer(Modifier.width(4.dp))
                        Text("添加", style = MaterialTheme.typography.labelLarge)
                    }
                }
                Text(
                    text = "支持公网中继加密配对或局域网直连",
                    style = MaterialTheme.typography.bodySmall,
                    color = TextMuted,
                )
            }

            Column(verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
                if (targets.isEmpty()) {
                    Text(
                        text = "尚未添加 Tuka 目标。点击右上角「添加」，粘贴配对链接或手动填写地址与 Token。",
                        style = MaterialTheme.typography.bodySmall,
                        color = TextMuted,
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(vertical = SpacingMd),
                    )
                }
                targets.forEach { target ->
                    val selected = target.id == activeTargetId
                    val health = healthByTargetId[target.id]?.takeIf { it.targetKey == tukaTargetHealthKey(target) }
                    val isUnhealthy = health?.state == TukaConnectionState.OFFLINE ||
                        health?.state == TukaConnectionState.AUTH_ERROR
                    val badgeColor = when (health?.state) {
                        TukaConnectionState.ONLINE -> Success
                        TukaConnectionState.CHECKING -> Color(0xFFD97706)
                        TukaConnectionState.OFFLINE, TukaConnectionState.AUTH_ERROR -> Danger
                        null -> TextSubtle
                    }
                    val badgeBg = when (health?.state) {
                        TukaConnectionState.ONLINE -> Success.copy(alpha = 0.12f)
                        TukaConnectionState.CHECKING -> Color(0xFFD97706).copy(alpha = 0.14f)
                        TukaConnectionState.OFFLINE, TukaConnectionState.AUTH_ERROR -> Danger.copy(alpha = 0.12f)
                        null -> Border.copy(alpha = 0.35f)
                    }
                    val badgeLabel = when (health?.state) {
                        TukaConnectionState.ONLINE -> {
                            val ms = health.latencyMs
                            if (ms != null && ms > 0L) "在线 · ${ms}ms" else "在线"
                        }
                        TukaConnectionState.CHECKING -> "检测中…"
                        TukaConnectionState.AUTH_ERROR -> "鉴权失败"
                        TukaConnectionState.OFFLINE -> "离线"
                        null -> "未检测"
                    }
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(14.dp))
                            .background(
                                when {
                                    selected && isUnhealthy -> Danger.copy(alpha = 0.06f)
                                    selected -> PrimaryContainer.copy(alpha = 0.5f)
                                    else -> Card
                                },
                            )
                            .border(
                                width = 1.dp,
                                color = when {
                                    selected && isUnhealthy -> Danger.copy(alpha = 0.6f)
                                    selected -> Primary
                                    else -> Border
                                },
                                shape = RoundedCornerShape(14.dp),
                            )
                            .clickable {
                                onSelectTarget(target.id)
                                onDismiss()
                            }
                            .padding(horizontal = SpacingMd, vertical = SpacingMd)
                            .testTag("tuka.target.item.${target.id}"),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(SpacingSm),
                    ) {
                        Box(
                            modifier = Modifier
                                .size(22.dp)
                                .clip(CircleShape)
                                .background(
                                    when {
                                        selected && isUnhealthy -> Danger
                                        selected -> Primary
                                        else -> badgeColor.copy(alpha = 0.25f)
                                    },
                                ),
                            contentAlignment = Alignment.Center,
                        ) {
                            if (selected) {
                                Icon(
                                    imageVector = Icons.Default.Check,
                                    contentDescription = "当前选中",
                                    tint = MaterialTheme.colorScheme.onPrimary,
                                    modifier = Modifier.size(14.dp),
                                )
                            } else {
                                Box(
                                    modifier = Modifier
                                        .size(8.dp)
                                        .clip(CircleShape)
                                        .background(badgeColor),
                                )
                            }
                        }
                        Column(
                            modifier = Modifier.weight(1f),
                            verticalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            Text(
                                text = target.name,
                                style = MaterialTheme.typography.bodyLarge,
                                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                                color = TextPrimary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            FlowRow(
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                                verticalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                if (target.isRelayV2) {
                                    TargetBadgePill(
                                        text = "端到端加密",
                                        color = Primary,
                                        background = PrimaryContainer,
                                        leadingIcon = Icons.Default.Lock,
                                    )
                                } else {
                                    TargetBadgePill(
                                        text = "自定义直连",
                                        color = TextMuted,
                                        background = Border.copy(alpha = 0.35f),
                                        leadingIcon = Icons.Default.Language,
                                    )
                                }
                                TargetBadgePill(
                                    text = badgeLabel,
                                    color = badgeColor,
                                    background = badgeBg,
                                    modifier = Modifier.testTag("tuka.target.status.${target.id}"),
                                )
                                if (health?.state == TukaConnectionState.ONLINE &&
                                    health.capabilities?.features?.mcpTools == true
                                ) {
                                    TargetBadgePill(
                                        text = "MCP（本机桌面管理）",
                                        color = TextMuted,
                                        background = Border.copy(alpha = 0.35f),
                                    )
                                }
                            }
                            val showMessageLine = (isUnhealthy || health?.state == TukaConnectionState.CHECKING) &&
                                !health?.message.isNullOrBlank()
                            if (showMessageLine) {
                                Text(
                                    text = health?.message.orEmpty(),
                                    style = MaterialTheme.typography.labelSmall,
                                    color = if (isUnhealthy) Danger else TextSubtle,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        }
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(2.dp),
                        ) {
                            IconButton(
                                onClick = {
                                    editingTarget = target
                                    editorOpen = true
                                },
                                modifier = Modifier.size(34.dp),
                            ) {
                                Icon(
                                    imageVector = Icons.Default.Edit,
                                    contentDescription = "编辑目标",
                                    tint = TextMuted,
                                    modifier = Modifier.size(18.dp),
                                )
                            }
                            IconButton(
                                onClick = { deleteConfirmTarget = target },
                                modifier = Modifier.size(34.dp),
                            ) {
                                Icon(
                                    imageVector = Icons.Default.Delete,
                                    contentDescription = "移除目标",
                                    tint = Danger,
                                    modifier = Modifier.size(18.dp),
                                )
                            }
                        }
                    }
                }
            }

            Spacer(modifier = Modifier.height(SpacingMd))
        }
    }

    if (editorOpen) {
        TukaTargetEditorDialog(
            initial = editingTarget,
            onDismiss = { editorOpen = false },
            onTest = onTestTarget,
            onSave = { name, baseUrl, token ->
                val result = onSaveTarget(editingTarget?.id, name, baseUrl, token)
                if (result.isSuccess) {
                    editorOpen = false
                    onDismiss()
                }
                result
            },
        )
    }

    deleteConfirmTarget?.let { target ->
        AlertDialog(
            onDismissRequest = { deleteConfirmTarget = null },
            title = { Text("移除连接目标？") },
            text = {
                Text(
                    if (target.isRelayV2) {
                        "将移除「${target.name}」，并清除本地保存的设备凭据。如需彻底吊销，请在目标端「已配对设备」中撤销。"
                    } else {
                        "将移除「${target.name}」，本地保存的凭据也会清除。"
                    },
                )
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        deleteConfirmTarget = null
                        onDeleteTarget(target.id)
                    },
                ) {
                    Text("移除", color = Danger)
                }
            },
            dismissButton = {
                TextButton(onClick = { deleteConfirmTarget = null }) {
                    Text("取消")
                }
            },
        )
    }
}

@Composable
private fun TargetBadgePill(
    text: String,
    color: Color,
    background: Color,
    modifier: Modifier = Modifier,
    leadingIcon: ImageVector? = null,
) {
    Row(
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(3.dp),
        modifier = modifier
            .clip(RoundedCornerShape(999.dp))
            .background(background)
            .padding(horizontal = 7.dp, vertical = 2.dp),
    ) {
        if (leadingIcon != null) {
            Icon(
                imageVector = leadingIcon,
                contentDescription = null,
                tint = color,
                modifier = Modifier.size(11.dp),
            )
        }
        Text(
            text = text,
            style = MaterialTheme.typography.labelSmall,
            color = color,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

private enum class EditorMode {
    PAIR,
    MANUAL,
}

private data class ParsedV2Pair(
    val raw: String,
    val baseUrl: String,
    val token: String,
    val defaultName: String,
    val relayHost: String,
    val fingerprint: String,
)

private fun formatFingerprintTwoLines(fingerprint: String): String =
    if (fingerprint.length == 64) {
        "${fingerprint.substring(0, 32)}\n${fingerprint.substring(32)}"
    } else {
        fingerprint
    }

@OptIn(ExperimentalComposeUiApi::class)
@Composable
private fun TukaTargetEditorDialog(
    initial: TukaTarget?,
    onDismiss: () -> Unit,
    onTest: suspend (baseUrl: String, token: String) -> Result<TukaCapabilitiesResponse>,
    onSave: (name: String, baseUrl: String, token: String) -> Result<TukaTarget>,
) {
    val scope = rememberCoroutineScope()
    val isEdit = initial != null
    val initialIsRelay = initial?.isRelayV2 == true

    var mode by remember(initial?.id) {
        mutableStateOf(
            if (isEdit && !initialIsRelay) EditorMode.MANUAL else EditorMode.PAIR,
        )
    }
    var connectUri by remember(initial?.id) { mutableStateOf("") }
    var parsedPair by remember(initial?.id) { mutableStateOf<ParsedV2Pair?>(null) }
    var pairError by remember(initial?.id) { mutableStateOf<String?>(null) }
    var autoFilledName by remember(initial?.id) { mutableStateOf<String?>(null) }
    var name by remember(initial?.id) { mutableStateOf(initial?.name.orEmpty()) }
    var baseUrl by remember(initial?.id) { mutableStateOf(initial?.baseUrl ?: "https://") }
    var token by remember(initial?.id) { mutableStateOf(initial?.token.orEmpty()) }
    var testing by remember { mutableStateOf(false) }
    var pairing by remember { mutableStateOf(false) }
    var statusMessage by remember { mutableStateOf<String?>(null) }
    var statusIsError by remember { mutableStateOf(false) }

    val existingRelayInfo = remember(initial?.id, initial?.baseUrl) {
        if (initial != null && initial.isRelayV2) parseRelayEndpointInfo(initial.baseUrl) else null
    }

    fun handlePairUriInput(rawValue: String) {
        connectUri = rawValue
        statusMessage = null
        statusIsError = false
        val trimmed = rawValue.trim()
        if (trimmed.isEmpty()) {
            parsedPair = null
            pairError = null
            return
        }
        if (parsedPair?.raw == trimmed) {
            pairError = null
            return
        }
        val parsed = parseTukaConnectUri(trimmed)
        if (parsed == null) {
            parsedPair = null
            pairError = "配对链接格式无效，请完整粘贴 tuka://connect 链接"
            return
        }
        if (parsed.version == "2") {
            val info = parseRelayEndpointInfo(parsed.baseUrl)
            if (info == null) {
                parsedPair = null
                pairError = "配对链接中的中继地址无效"
                return
            }
            if (isEdit && existingRelayInfo != null && existingRelayInfo.fingerprint != info.fingerprint) {
                parsedPair = null
                pairError = "该配对链接属于另一台设备（设备指纹不匹配），如需连接新设备请返回后添加新目标"
                return
            }
            if (!isEdit && (name.isBlank() || name.trim() == autoFilledName)) {
                name = parsed.name
                autoFilledName = parsed.name
            }
            parsedPair = ParsedV2Pair(
                raw = trimmed,
                baseUrl = parsed.baseUrl,
                token = parsed.token,
                defaultName = parsed.name,
                relayHost = info.host,
                fingerprint = info.fingerprint,
            )
            pairError = null
            return
        }
        // Legacy v=1 direct/LAN link pasted into Pair tab.
        if (!isEdit) {
            mode = EditorMode.MANUAL
            connectUri = ""
            parsedPair = null
            pairError = null
            name = name.ifBlank { parsed.name }
            baseUrl = parsed.baseUrl
            token = parsed.token
            statusMessage = "已识别局域网 / HTTP(S) 直连链接，已自动切换到手动直连并预填"
            statusIsError = false
        } else {
            parsedPair = null
            pairError = "当前为端到端加密中继目标，请粘贴公网中继（v=2）配对链接"
        }
    }

    AlertDialog(
        onDismissRequest = { if (!pairing) onDismiss() },
        modifier = Modifier.semantics { testTagsAsResourceId = true },
        title = {
            Text(
                when {
                    !isEdit -> "添加 Tuka 目标"
                    initialIsRelay -> "编辑加密中继目标"
                    else -> "编辑 Tuka 目标"
                },
            )
        },
        text = {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(SpacingSm),
            ) {
                if (!isEdit) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(12.dp))
                            .background(Border.copy(alpha = 0.28f))
                            .padding(3.dp),
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        val tabs = listOf(
                            Triple(EditorMode.PAIR, "配对连接", Icons.Default.Lock),
                            Triple(EditorMode.MANUAL, "手动直连", Icons.Default.Language),
                        )
                        tabs.forEach { (tabMode, label, icon) ->
                            val active = mode == tabMode
                            Row(
                                modifier = Modifier
                                    .weight(1f)
                                    .clip(RoundedCornerShape(9.dp))
                                    .background(if (active) Card else Color.Transparent)
                                    .clickable {
                                        if (mode != tabMode) {
                                            mode = tabMode
                                            statusMessage = null
                                            statusIsError = false
                                            if (tabMode == EditorMode.MANUAL) {
                                                if (token.startsWith("t2.")) token = ""
                                                if (parseRelayEndpointInfo(baseUrl) != null) baseUrl = "https://"
                                            }
                                        }
                                    }
                                    .padding(vertical = 7.dp)
                                    .testTag(
                                        if (tabMode == EditorMode.PAIR) "tuka.target.tab.pair" else "tuka.target.tab.manual",
                                    ),
                                horizontalArrangement = Arrangement.Center,
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Icon(
                                    imageVector = icon,
                                    contentDescription = null,
                                    tint = if (active) Primary else TextMuted,
                                    modifier = Modifier.size(14.dp),
                                )
                                Spacer(Modifier.width(4.dp))
                                Text(
                                    text = label,
                                    style = MaterialTheme.typography.labelMedium,
                                    fontWeight = if (active) FontWeight.SemiBold else FontWeight.Medium,
                                    color = if (active) TextPrimary else TextMuted,
                                )
                            }
                        }
                    }
                }

                if (mode == EditorMode.PAIR) {
                    if (isEdit) {
                        OutlinedTextField(
                            value = name,
                            onValueChange = { name = it },
                            label = { Text("目标名称") },
                            placeholder = { Text("如：Windows 桌面 Tuka") },
                            singleLine = true,
                            modifier = Modifier
                                .fillMaxWidth()
                                .testTag("tuka.target.nameInput"),
                        )

                        if (existingRelayInfo != null) {
                            Column(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clip(RoundedCornerShape(12.dp))
                                    .background(PrimaryContainer.copy(alpha = 0.35f))
                                    .border(1.dp, Primary.copy(alpha = 0.25f), RoundedCornerShape(12.dp))
                                    .padding(SpacingMd),
                                verticalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                                ) {
                                    Icon(
                                        imageVector = Icons.Default.Lock,
                                        contentDescription = null,
                                        tint = Primary,
                                        modifier = Modifier.size(15.dp),
                                    )
                                    Text(
                                        text = "端到端加密 · 公网中继",
                                        style = MaterialTheme.typography.labelLarge,
                                        fontWeight = FontWeight.SemiBold,
                                        color = TextPrimary,
                                    )
                                }
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                ) {
                                    Text("中继节点", style = MaterialTheme.typography.labelSmall, color = TextMuted)
                                    Text(
                                        text = existingRelayInfo.host,
                                        style = MaterialTheme.typography.labelSmall,
                                        fontFamily = FontFamily.Monospace,
                                        color = TextPrimary,
                                    )
                                }
                                Text("目标设备指纹", style = MaterialTheme.typography.labelSmall, color = TextMuted)
                                Text(
                                    text = formatFingerprintTwoLines(existingRelayInfo.fingerprint),
                                    style = MaterialTheme.typography.bodySmall.copy(
                                        fontFamily = FontFamily.Monospace,
                                        fontSize = 11.sp,
                                        lineHeight = 15.sp,
                                    ),
                                    color = TextPrimary,
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .clip(RoundedCornerShape(8.dp))
                                        .background(Card)
                                        .border(1.dp, Border, RoundedCornerShape(8.dp))
                                        .padding(horizontal = 8.dp, vertical = 6.dp),
                                )
                                Text(
                                    text = "使用独立设备凭据直连中继，可在目标端「已配对设备」中随时撤销。",
                                    style = MaterialTheme.typography.labelSmall,
                                    color = TextMuted,
                                )
                            }
                        }

                        Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                            Text(
                                text = "重新配对（可选）",
                                style = MaterialTheme.typography.labelMedium,
                                fontWeight = FontWeight.Medium,
                                color = TextPrimary,
                            )
                            Text(
                                text = "若目标端撤销了本设备授权或重置密钥，粘贴新配对链接即可原地更新凭据。",
                                style = MaterialTheme.typography.labelSmall,
                                color = TextMuted,
                            )
                            OutlinedTextField(
                                value = connectUri,
                                onValueChange = ::handlePairUriInput,
                                label = { Text("新配对链接") },
                                placeholder = { Text("tuka://connect?v=2&url=...&pair=...") },
                                leadingIcon = {
                                    Icon(Icons.Default.Link, contentDescription = null, modifier = Modifier.size(18.dp))
                                },
                                trailingIcon = if (connectUri.isNotEmpty()) {
                                    {
                                        IconButton(onClick = { handlePairUriInput("") }) {
                                            Icon(Icons.Default.Close, contentDescription = "清空", modifier = Modifier.size(16.dp))
                                        }
                                    }
                                } else {
                                    null
                                },
                                singleLine = true,
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .testTag("tuka.target.uriInput"),
                            )
                            pairError?.let { err ->
                                Text(err, style = MaterialTheme.typography.labelSmall, color = Danger)
                            }
                            parsedPair?.let { pair ->
                                Text(
                                    text = "已识别同一设备的新配对码（${pair.relayHost}），点击下方按钮立即重新配对。",
                                    style = MaterialTheme.typography.labelSmall,
                                    color = Success,
                                )
                            }
                        }
                    } else {
                        Text(
                            text = "可直接用系统相机扫描桌面端二维码，或粘贴「设置 → 远程访问 → 公网中继」/ tukad pair 生成的一次性配对链接。",
                            style = MaterialTheme.typography.bodySmall,
                            color = TextMuted,
                        )

                        OutlinedTextField(
                            value = connectUri,
                            onValueChange = ::handlePairUriInput,
                            label = { Text("粘贴 tuka://connect 配对链接") },
                            placeholder = { Text("tuka://connect?v=2&url=...&pair=...") },
                            leadingIcon = {
                                Icon(Icons.Default.Link, contentDescription = null, modifier = Modifier.size(18.dp))
                            },
                            trailingIcon = if (connectUri.isNotEmpty()) {
                                {
                                    IconButton(onClick = { handlePairUriInput("") }) {
                                        Icon(Icons.Default.Close, contentDescription = "清空", modifier = Modifier.size(16.dp))
                                    }
                                }
                            } else {
                                null
                            },
                            singleLine = true,
                            modifier = Modifier
                                .fillMaxWidth()
                                .testTag("tuka.target.uriInput"),
                        )

                        pairError?.let { err ->
                            Text(err, style = MaterialTheme.typography.labelSmall, color = Danger)
                        }

                        parsedPair?.let { pair ->
                            Column(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clip(RoundedCornerShape(12.dp))
                                    .background(PrimaryContainer.copy(alpha = 0.42f))
                                    .border(1.dp, Primary.copy(alpha = 0.3f), RoundedCornerShape(12.dp))
                                    .padding(SpacingMd),
                                verticalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                Row(
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                                ) {
                                    Icon(
                                        imageVector = Icons.Default.Lock,
                                        contentDescription = null,
                                        tint = Primary,
                                        modifier = Modifier.size(15.dp),
                                    )
                                    Text(
                                        text = "已识别端到端加密中继",
                                        style = MaterialTheme.typography.labelLarge,
                                        fontWeight = FontWeight.SemiBold,
                                        color = Primary,
                                    )
                                }
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                ) {
                                    Text("中继节点", style = MaterialTheme.typography.labelSmall, color = TextMuted)
                                    Text(
                                        text = pair.relayHost,
                                        style = MaterialTheme.typography.labelSmall,
                                        fontFamily = FontFamily.Monospace,
                                        color = TextPrimary,
                                    )
                                }
                                Text("目标设备指纹（供核对）", style = MaterialTheme.typography.labelSmall, color = TextMuted)
                                Text(
                                    text = formatFingerprintTwoLines(pair.fingerprint),
                                    style = MaterialTheme.typography.bodySmall.copy(
                                        fontFamily = FontFamily.Monospace,
                                        fontSize = 11.sp,
                                        lineHeight = 15.sp,
                                    ),
                                    color = TextPrimary,
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .clip(RoundedCornerShape(8.dp))
                                        .background(Card)
                                        .border(1.dp, Border, RoundedCornerShape(8.dp))
                                        .padding(horizontal = 8.dp, vertical = 6.dp),
                                )
                                Text(
                                    text = "一次性配对码认证后自动保存独立设备凭据，端到端加密通信，可在目标端「已配对设备」中随时撤销。",
                                    style = MaterialTheme.typography.labelSmall,
                                    color = TextMuted,
                                )
                            }

                            OutlinedTextField(
                                value = name,
                                onValueChange = { name = it },
                                label = { Text("目标名称") },
                                placeholder = { Text("如：Windows 桌面 Tuka") },
                                singleLine = true,
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .testTag("tuka.target.nameInput"),
                            )
                        }
                    }
                } else {
                    OutlinedTextField(
                        value = name,
                        onValueChange = { name = it },
                        label = { Text("目标名称") },
                        placeholder = { Text("如：Windows 桌面 Tuka") },
                        singleLine = true,
                        modifier = Modifier
                            .fillMaxWidth()
                            .testTag("tuka.target.nameInput"),
                    )
                    OutlinedTextField(
                        value = baseUrl,
                        onValueChange = { baseUrl = it },
                        label = { Text("服务地址（Base URL）") },
                        placeholder = { Text("https://tuka.arloor.com 或 http://192.168.x.x:18789") },
                        singleLine = true,
                        modifier = Modifier
                            .fillMaxWidth()
                            .testTag("tuka.target.urlInput"),
                    )
                    OutlinedTextField(
                        value = token,
                        onValueChange = { token = it },
                        visualTransformation = PasswordVisualTransformation(),
                        label = { Text("Bearer Token（至少 32 位）") },
                        placeholder = { Text("粘贴 Tuka 远程访问 Token") },
                        maxLines = 3,
                        modifier = Modifier
                            .fillMaxWidth()
                            .testTag("tuka.target.tokenInput"),
                    )

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(SpacingSm),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        OutlinedButton(
                            enabled = !testing,
                            onClick = {
                                val normalized = normalizeTukaBaseUrl(baseUrl)
                                if (parseRelayEndpointInfo(normalized) != null) {
                                    statusIsError = true
                                    statusMessage = "公网中继地址需通过配对链接添加，请切换到「配对连接」标签页"
                                    return@OutlinedButton
                                }
                                testing = true
                                statusMessage = null
                                statusIsError = false
                                scope.launch {
                                    val res = onTest(baseUrl, token)
                                    testing = false
                                    res.onSuccess { caps ->
                                        statusIsError = false
                                        val modeLabel = if (caps.mode == "headless") "无头模式" else "桌面模式"
                                        statusMessage = "连接成功 · ${caps.app} ${caps.version}（$modeLabel）"
                                    }.onFailure { err ->
                                        statusIsError = true
                                        statusMessage = err.message ?: "连接失败"
                                    }
                                }
                            },
                            border = BorderStroke(1.dp, Border),
                            modifier = Modifier.testTag("tuka.target.test"),
                        ) {
                            if (testing) {
                                LoadingSpinner(modifier = Modifier.size(14.dp), strokeWidth = 2.dp)
                                Spacer(Modifier.width(6.dp))
                            }
                            Text("测试连接")
                        }
                    }
                }

                statusMessage?.let { msg ->
                    NoticeBanner(
                        text = msg,
                        tone = if (statusIsError) BannerTone.Error else BannerTone.Info,
                    )
                }
            }
        },
        confirmButton = {
            val confirmEnabled = when {
                pairing -> false
                mode == EditorMode.PAIR && !isEdit -> parsedPair != null
                else -> true
            }
            val confirmLabel = when {
                mode == EditorMode.PAIR && pairing -> "配对中…"
                mode == EditorMode.PAIR && isEdit && parsedPair != null -> "重新配对并连接"
                mode == EditorMode.PAIR && isEdit -> "保存名称"
                mode == EditorMode.PAIR -> "配对并连接"
                else -> "保存并连接"
            }
            Button(
                enabled = confirmEnabled,
                onClick = {
                    if (mode == EditorMode.PAIR) {
                        if (isEdit && parsedPair == null) {
                            val res = onSave(name, initial!!.baseUrl, initial.token)
                            res.onFailure { err ->
                                statusIsError = true
                                statusMessage = err.message ?: "保存失败"
                            }
                            return@Button
                        }
                        val pair = parsedPair ?: run {
                            statusIsError = true
                            statusMessage = "请先粘贴有效的公网中继配对链接"
                            return@Button
                        }
                        pairing = true
                        statusMessage = null
                        statusIsError = false
                        scope.launch {
                            val testRes = onTest(pair.baseUrl, pair.token)
                            pairing = false
                            testRes.onSuccess {
                                val resolvedName = name.trim().ifEmpty { pair.defaultName }
                                val saveRes = onSave(resolvedName, pair.baseUrl, pair.token)
                                saveRes.onFailure { err ->
                                    statusIsError = true
                                    statusMessage = err.message ?: "保存失败"
                                }
                            }.onFailure { err ->
                                statusIsError = true
                                statusMessage = err.message ?: "端到端配对失败"
                            }
                        }
                        return@Button
                    }

                    val normalized = normalizeTukaBaseUrl(baseUrl)
                    if (parseRelayEndpointInfo(normalized) != null) {
                        statusIsError = true
                        statusMessage = "公网中继地址需通过配对链接添加，请切换到「配对连接」标签页"
                        return@Button
                    }
                    val res = onSave(name, baseUrl, token)
                    res.onFailure { err ->
                        statusIsError = true
                        statusMessage = err.message ?: "保存失败"
                    }
                },
                modifier = Modifier.testTag("tuka.target.save"),
            ) {
                if (pairing) {
                    LoadingSpinner(modifier = Modifier.size(14.dp), strokeWidth = 2.dp)
                    Spacer(Modifier.width(6.dp))
                }
                Text(confirmLabel)
            }
        },
        dismissButton = {
            TextButton(
                enabled = !pairing,
                onClick = onDismiss,
            ) {
                Text("取消")
            }
        },
    )
}
