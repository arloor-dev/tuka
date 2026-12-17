package com.anonymous.stocknative.nativeapp.feature.agent

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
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
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Edit
import androidx.compose.material.icons.filled.Link
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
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
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.anonymous.stocknative.nativeapp.core.agent.TukaCapabilitiesResponse
import com.anonymous.stocknative.nativeapp.core.agent.TukaConnectionState
import com.anonymous.stocknative.nativeapp.core.agent.TukaTarget
import com.anonymous.stocknative.nativeapp.core.agent.TukaTargetHealth
import com.anonymous.stocknative.nativeapp.core.agent.displayTukaTargetEndpoint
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

@OptIn(ExperimentalMaterial3Api::class, ExperimentalComposeUiApi::class)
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
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(SpacingXs),
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = "Tuka 连接目标",
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold,
                        color = TextPrimary,
                    )
                    Text(
                        text = "默认云端目标经登录态服务端代理连接，也可添加桌面端或局域网直连 Tuka 实例",
                        style = MaterialTheme.typography.bodySmall,
                        color = TextMuted,
                    )
                }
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

            Column(verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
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
                        TukaConnectionState.AUTH_ERROR -> if (health.requiresLogin) "需登录" else "鉴权失败"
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
                        Column(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                Text(
                                    text = target.name,
                                    style = MaterialTheme.typography.bodyMedium,
                                    fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                                    color = TextPrimary,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                    modifier = Modifier.weight(1f, fill = false),
                                )
                                if (target.isBuiltIn) {
                                    Text(
                                        text = "默认",
                                        style = MaterialTheme.typography.labelSmall,
                                        color = Primary,
                                        modifier = Modifier
                                            .clip(RoundedCornerShape(999.dp))
                                            .background(PrimaryContainer)
                                            .padding(horizontal = 6.dp, vertical = 1.dp),
                                    )
                                }
                                Text(
                                    text = badgeLabel,
                                    style = MaterialTheme.typography.labelSmall,
                                    color = badgeColor,
                                    modifier = Modifier
                                        .clip(RoundedCornerShape(999.dp))
                                        .background(badgeBg)
                                        .padding(horizontal = 6.dp, vertical = 1.dp)
                                        .testTag("tuka.target.status.${target.id}"),
                                )
                            }
                            Text(
                                text = displayTukaTargetEndpoint(target),
                                style = MaterialTheme.typography.bodySmall,
                                color = TextSubtle,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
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
                        if (!target.isBuiltIn) {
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
                                    contentDescription = "删除目标",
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
            title = { Text("删除连接目标？") },
            text = { Text("将移除「${target.name}」（${target.baseUrl}），本地保存的凭据也会清除。") },
            confirmButton = {
                TextButton(
                    onClick = {
                        deleteConfirmTarget = null
                        onDeleteTarget(target.id)
                    },
                ) {
                    Text("删除", color = Danger)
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

@OptIn(ExperimentalComposeUiApi::class)
@Composable
private fun TukaTargetEditorDialog(
    initial: TukaTarget?,
    onDismiss: () -> Unit,
    onTest: suspend (baseUrl: String, token: String) -> Result<TukaCapabilitiesResponse>,
    onSave: (name: String, baseUrl: String, token: String) -> Result<TukaTarget>,
) {
    val scope = rememberCoroutineScope()
    var connectUri by remember { mutableStateOf("") }
    var name by remember(initial?.id) { mutableStateOf(initial?.name.orEmpty()) }
    var baseUrl by remember(initial?.id) { mutableStateOf(initial?.baseUrl ?: "https://") }
    var token by remember(initial?.id) { mutableStateOf(initial?.token.orEmpty()) }
    var testing by remember { mutableStateOf(false) }
    var statusMessage by remember { mutableStateOf<String?>(null) }
    var statusIsError by remember { mutableStateOf(false) }

    AlertDialog(
        onDismissRequest = onDismiss,
        modifier = Modifier.semantics { testTagsAsResourceId = true },
        title = { Text(if (initial == null) "添加 Tuka 目标" else "编辑 Tuka 目标") },
        text = {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(SpacingSm),
            ) {
                if (initial == null) {
                    OutlinedTextField(
                        value = connectUri,
                        onValueChange = {
                            connectUri = it
                            parseTukaConnectUri(it)?.let { parsed ->
                                name = parsed.name
                                baseUrl = parsed.baseUrl
                                token = parsed.token
                                statusMessage = "已从配对链接解析地址与 Token"
                                statusIsError = false
                            }
                        },
                        label = { Text("粘贴 tuka://connect 配对链接（可选）") },
                        placeholder = { Text("tuka://connect?v=2&url=...&pair=...") },
                        leadingIcon = { Icon(Icons.Default.Link, contentDescription = null, modifier = Modifier.size(18.dp)) },
                        singleLine = true,
                        modifier = Modifier
                            .fillMaxWidth()
                            .testTag("tuka.target.uriInput"),
                    )
                    HorizontalDivider(color = Border)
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
                    readOnly = token.startsWith("t2."),
                    visualTransformation = androidx.compose.ui.text.input.PasswordVisualTransformation(),
                    label = { Text(if (token.startsWith("t2.")) "端到端加密 · 设备凭据" else "Bearer Token（至少 32 位）") },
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
                            testing = true
                            statusMessage = null
                            statusIsError = false
                            scope.launch {
                                val res = onTest(baseUrl, token)
                                testing = false
                                res.onSuccess { caps ->
                                    statusIsError = false
                                    val modeLabel = if (caps.mode == "headless") "无头云端模式" else "桌面模式"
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

                statusMessage?.let { msg ->
                    NoticeBanner(
                        text = msg,
                        tone = if (statusIsError) BannerTone.Error else BannerTone.Info,
                    )
                }
            }
        },
        confirmButton = {
            Button(
                onClick = {
                    val res = onSave(name, baseUrl, token)
                    res.onFailure { err ->
                        statusIsError = true
                        statusMessage = err.message ?: "保存失败"
                    }
                },
                modifier = Modifier.testTag("tuka.target.save"),
            ) {
                Text("保存并连接")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text("取消")
            }
        },
    )
}
