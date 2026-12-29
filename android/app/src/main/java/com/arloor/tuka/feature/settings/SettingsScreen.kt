package com.arloor.tuka.feature.settings

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.animateContentSize
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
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
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Check
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.RadioButton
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
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle as collectState
import com.arloor.tuka.BuildConfig
import com.arloor.tuka.core.agent.TukaConnectionState
import com.arloor.tuka.core.agent.agentModelIcon
import com.arloor.tuka.core.agent.agentModelLabel
import com.arloor.tuka.core.agent.agentModelSubtitle
import com.arloor.tuka.core.agent.agentThinkingLevelLabel
import com.arloor.tuka.core.agent.displayTukaTargetConnectionSummary
import com.arloor.tuka.feature.agent.TukaTargetManagerSheet
import com.arloor.tuka.core.data.AuthManager
import com.arloor.tuka.core.data.HomeTab
import com.arloor.tuka.core.model.AppReleaseCheckResult
import com.arloor.tuka.core.update.ApkInstallLaunchResult
import com.arloor.tuka.core.update.ApkUpdater
import com.arloor.tuka.core.update.UpdateChannel
import kotlinx.coroutines.Job
import kotlinx.coroutines.ensureActive
import com.arloor.tuka.core.util.formatBytes
import com.arloor.tuka.core.util.openUrl
import com.arloor.tuka.ui.BannerTone
import com.arloor.tuka.ui.LoginCard
import com.arloor.tuka.ui.Border
import com.arloor.tuka.ui.Card
import com.arloor.tuka.ui.CardCornerRadius
import com.arloor.tuka.ui.Danger
import com.arloor.tuka.ui.DangerBorder
import com.arloor.tuka.ui.LoadingSpinner
import com.arloor.tuka.ui.NoticeBanner
import com.arloor.tuka.ui.PageHorizontalPadding
import com.arloor.tuka.ui.Primary
import com.arloor.tuka.ui.PrimaryContainer
import com.arloor.tuka.ui.SectionCard
import com.arloor.tuka.ui.SpacingLg
import com.arloor.tuka.ui.SpacingMd
import com.arloor.tuka.ui.SpacingSm
import com.arloor.tuka.ui.SpacingXl
import com.arloor.tuka.ui.SpacingXs
import com.arloor.tuka.ui.Success
import com.arloor.tuka.ui.SyncExpandedBottomSheetOnHeightChange
import com.arloor.tuka.ui.TextMuted
import com.arloor.tuka.ui.TextPrimary
import com.arloor.tuka.ui.TextSubtle
import com.arloor.tuka.ui.agentModelIconTint
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlin.math.roundToInt

@OptIn(ExperimentalComposeUiApi::class)
@Composable
fun SettingsScreen(
    viewModel: SettingsViewModel,
    authManager: AuthManager,
    onOpenSkills: () -> Unit = {},
    onOpenSchedules: () -> Unit = {},
    onOpenMemories: () -> Unit = {},
) {
    val uiState by viewModel.uiState.collectState()
    val authState by authManager.state.collectState()
    val context = LocalContext.current
    val coroutineScope = rememberCoroutineScope()
    val apkUpdater = remember { ApkUpdater(context) }
    var updateChannelPickerOpen by remember { mutableStateOf(false) }
    var downloadJob by remember { mutableStateOf<Job?>(null) }
    var downloadingApk by remember { mutableStateOf(false) }
    var downloadedBytes by remember { mutableStateOf(0L) }
    var downloadTotalBytes by remember { mutableStateOf(0L) }
    var updateActionError by remember { mutableStateOf<String?>(null) }
    var updateActionMessage by remember { mutableStateOf<String?>(null) }
    var modelPickerOpen by remember { mutableStateOf(false) }
    var chatModelPickerOpen by remember { mutableStateOf(false) }
    var thinkingPickerOpen by remember { mutableStateOf(false) }
    var targetManagerOpen by remember { mutableStateOf(false) }
    var homeTabPickerOpen by remember { mutableStateOf(false) }
    var showLogin by remember { mutableStateOf(false) }
    var feishuSheetOpen by remember { mutableStateOf(false) }
    var unbindFeishuOpen by remember { mutableStateOf(false) }
    var logoutConfirmOpen by remember { mutableStateOf(false) }

    fun onInstallLaunchResult(result: ApkInstallLaunchResult?) {
        when (result) {
            null -> Unit
            ApkInstallLaunchResult.InstallerOpened -> {
                updateActionError = null
                updateActionMessage = "下载完成，已拉起安装页面"
            }
            is ApkInstallLaunchResult.NeedUnknownSourcePermission -> {
                updateActionError = null
                updateActionMessage = "请允许安装未知应用，返回后将自动继续安装"
            }
            is ApkInstallLaunchResult.Failed -> {
                updateActionError = "无法拉起安装页面：${result.reason}"
                updateActionMessage = null
            }
        }
    }

    fun resumePendingInstallAfterReturning() {
        val immediate = apkUpdater.resumePendingInstallIfPossible()
        if (immediate != null) {
            onInstallLaunchResult(immediate)
            return
        }
        if (apkUpdater.pendingInstallApk() == null) {
            return
        }
        updateActionError = null
        updateActionMessage = "请允许安装未知应用，返回后将自动继续安装"
        coroutineScope.launch {
            delay(400)
            onInstallLaunchResult(apkUpdater.resumePendingInstallIfPossible())
        }
    }

    val unknownSourceLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.StartActivityForResult(),
    ) {
        resumePendingInstallAfterReturning()
    }

    val lifecycleOwner = LocalLifecycleOwner.current
    DisposableEffect(lifecycleOwner) {
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_RESUME) {
                resumePendingInstallAfterReturning()
                viewModel.onForeground()
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose { lifecycleOwner.lifecycle.removeObserver(observer) }
    }

    LaunchedEffect(Unit) {
        UpdateApkCleaner.cleanupDownloadedApks(context, apkUpdater.pendingInstallApk())
        viewModel.loadDefaultModel()
        viewModel.loadFeishuBind()
        resumePendingInstallAfterReturning()
    }

    val user = authState.user
    val loggedIn = !authState.token.isNullOrBlank()

    LaunchedEffect(loggedIn) {
        if (loggedIn) {
            showLogin = false
            viewModel.loadDefaultModel()
            viewModel.loadFeishuBind()
        }
    }
    val displayName = user?.username?.ifBlank { null } ?: user?.email?.ifBlank { null } ?: "当前未登录"
    val displayEmail = when {
        user == null -> "登录后可同步自选股"
        user.email.isNotBlank() && user.email != displayName -> user.email
        else -> user.email.ifBlank { "已登录" }
    }
    val updateInfo = uiState.updateInfo
    val waitingForStable = uiState.updateChannel == UpdateChannel.Stable && BuildConfig.VERSION_NAME.contains("-alpha.")
    val updateTrailing = when {
        uiState.checkingUpdate -> "检查中…"
        !uiState.updateError.isNullOrBlank() -> "检查失败"
        updateInfo?.hasUpdate == true -> formatAppVersion(updateInfo.latestVersion, updateInfo.latestVersionCode)
        updateInfo != null && waitingForStable -> "等待下一稳定版"
        updateInfo != null -> "已是最新"
        else -> null
    }

    fun startDownloadAndInstall(info: AppReleaseCheckResult) {
        if (downloadingApk || info != viewModel.uiState.value.updateInfo) return
        if (info.apkAsset == null) {
            openUrl(context, info.releasePageUrl)
            return
        }
        downloadJob = coroutineScope.launch {
            downloadingApk = true
            downloadedBytes = 0L
            downloadTotalBytes = info.apkAsset.size
            updateActionError = null
            updateActionMessage = null

            val apkFile = runCatching {
                apkUpdater.downloadApk(
                    info = info,
                    onProgress = { downloaded, total ->
                        downloadedBytes = downloaded
                        downloadTotalBytes = total
                    },
                )
            }.getOrElse { err ->
                ensureActive()
                updateActionError = err.message ?: "下载 APK 失败"
                downloadingApk = false
                return@launch
            }

            ensureActive()
            val launchResult = apkUpdater.launchInstall(apkFile)
            onInstallLaunchResult(launchResult)
            if (launchResult is ApkInstallLaunchResult.NeedUnknownSourcePermission) {
                unknownSourceLauncher.launch(launchResult.settingsIntent)
            }
            downloadingApk = false
        }
    }

    LazyColumn(
        modifier = Modifier
            .fillMaxSize()
            .semantics { testTagsAsResourceId = true }
            .testTag("settings.screen")
            .padding(horizontal = PageHorizontalPadding),
        contentPadding = PaddingValues(top = SpacingSm, bottom = SpacingXl),
        verticalArrangement = Arrangement.spacedBy(SpacingLg),
    ) {
        item {
            if (!loggedIn && showLogin) {
                LoginCard(
                    authenticating = authState.authenticating,
                    error = null,
                    onLogin = { username, password ->
                        authManager.login(username, password)
                    },
                )
            } else {
            SectionCard(
                modifier = Modifier.testTag("settings.profile"),
                contentPadding = SpacingLg,
            ) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .then(
                            if (!loggedIn) {
                                Modifier
                                    .clip(RoundedCornerShape(SpacingSm))
                                    .clickable { showLogin = true }
                                    .testTag("settings.loginEntry")
                            } else {
                                Modifier
                            },
                        ),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(SpacingMd),
                ) {
                    Box(
                        modifier = Modifier
                            .size(40.dp)
                            .background(PrimaryContainer, CircleShape),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            text = if (user == null) "?" else avatarGlyph(displayName),
                            style = MaterialTheme.typography.titleMedium,
                            color = Primary,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = displayName,
                            modifier = Modifier.testTag("settings.username"),
                            style = MaterialTheme.typography.titleMedium,
                            color = TextPrimary,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = displayEmail,
                            modifier = Modifier.testTag("settings.email"),
                            style = MaterialTheme.typography.bodySmall,
                            color = TextMuted,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                    if (loggedIn) {
                        OutlinedButton(
                            onClick = { logoutConfirmOpen = true },
                            enabled = !uiState.loggingOut,
                            modifier = Modifier
                                .heightIn(min = 36.dp)
                                .testTag("settings.logout"),
                            colors = ButtonDefaults.outlinedButtonColors(contentColor = TextMuted),
                            border = BorderStroke(1.dp, Border),
                            contentPadding = PaddingValues(horizontal = SpacingMd, vertical = 6.dp),
                        ) {
                            Text(
                                text = if (uiState.loggingOut) "退出中…" else "退出登录",
                                style = MaterialTheme.typography.bodySmall,
                            )
                        }
                    } else {
                        Icon(
                            imageVector = Icons.AutoMirrored.Filled.KeyboardArrowRight,
                            contentDescription = "去登录",
                            tint = TextSubtle,
                            modifier = Modifier.size(20.dp),
                        )
                    }
                }
                if (!uiState.accountError.isNullOrBlank()) {
                    Spacer(modifier = Modifier.height(SpacingMd))
                    NoticeBanner(text = uiState.accountError.orEmpty(), tone = BannerTone.Error)
                }
            }
            }
        }

        item {
            Column(verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
                SettingsSectionLabel("AI 助手")
                SettingsGroupCard {
                    if (uiState.targets.isEmpty()) {
                        SettingsRow(
                            title = "添加 Tuka 连接目标",
                            subtitle = "连接实例后可配置模型、记忆和定时任务",
                            modifier = Modifier.testTag("settings.tukaTarget"),
                            showChevron = true,
                            onClick = { targetManagerOpen = true },
                        )
                        return@SettingsGroupCard
                    }
                    val targetDotColor = when (uiState.targetConnectionState) {
                        TukaConnectionState.ONLINE -> Success
                        TukaConnectionState.CHECKING -> Color(0xFFD97706)
                        TukaConnectionState.OFFLINE, TukaConnectionState.AUTH_ERROR -> Danger
                    }
                    SettingsRow(
                        title = "Tuka 连接目标",
                        subtitle = displayTukaTargetConnectionSummary(uiState.activeTarget),
                        modifier = Modifier.testTag("settings.tukaTarget"),
                        showChevron = true,
                        onClick = { targetManagerOpen = true },
                        trailing = {
                            Box(
                                modifier = Modifier
                                    .size(8.dp)
                                    .clip(CircleShape)
                                    .background(targetDotColor),
                            )
                            Text(
                                text = uiState.activeTarget.name,
                                style = MaterialTheme.typography.bodyMedium,
                                color = if (uiState.targetConnectionState == TukaConnectionState.OFFLINE ||
                                    uiState.targetConnectionState == TukaConnectionState.AUTH_ERROR
                                ) Danger else Primary,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                                modifier = Modifier.widthIn(max = 150.dp),
                            )
                        },
                    )
                    SettingsGroupDivider()
                    SettingsRow(
                        title = "默认模型",
                        subtitle = "当前 Tuka 实例默认提供商",
                        modifier = Modifier.testTag("settings.defaultModel"),
                        enabled = !uiState.modelLoading && !uiState.modelSaving,
                        showChevron = true,
                        onClick = { modelPickerOpen = true },
                        trailing = {
                            if (uiState.modelLoading || uiState.modelSaving) {
                                LoadingSpinner(
                                    modifier = Modifier.size(16.dp),
                                    strokeWidth = 2.dp,
                                )
                            } else {
                                Icon(
                                    painter = painterResource(agentModelIcon(uiState.defaultModel)),
                                    contentDescription = null,
                                    tint = agentModelIconTint(uiState.defaultModel),
                                    modifier = Modifier.size(18.dp),
                                )
                                Text(
                                    text = uiState.modelNames[uiState.defaultModel] ?: agentModelLabel(uiState.defaultModel),
                                    style = MaterialTheme.typography.bodyMedium,
                                    color = TextMuted,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        },
                    )
                    SettingsGroupDivider()
                    SettingsRow(
                        title = "具体模型",
                        subtitle = "新对话默认使用的具体模型",
                        modifier = Modifier.testTag("settings.chatModel"),
                        enabled = !uiState.modelLoading && !uiState.modelSaving,
                        showChevron = true,
                        onClick = {
                            if (uiState.modelCatalog == null && !uiState.catalogLoading) {
                                viewModel.loadModelCatalog()
                            }
                            chatModelPickerOpen = true
                        },
                        trailing = {
                            if (uiState.modelSaving || uiState.catalogLoading) {
                                LoadingSpinner(modifier = Modifier.size(16.dp), strokeWidth = 2.dp)
                            } else {
                                Text(
                                    text = uiState.selectedChatModelId.ifBlank { "跟随默认" },
                                    style = MaterialTheme.typography.bodyMedium,
                                    color = TextMuted,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                    modifier = Modifier.widthIn(max = 172.dp),
                                )
                            }
                        },
                    )
                    SettingsGroupDivider()
                    SettingsRow(
                        title = "思考强度",
                        subtitle = "新对话默认思考深度",
                        modifier = Modifier.testTag("settings.thinkingLevel"),
                        enabled = !uiState.modelLoading && !uiState.modelSaving,
                        showChevron = true,
                        onClick = { thinkingPickerOpen = true },
                        trailing = {
                            if (uiState.modelSaving) {
                                LoadingSpinner(modifier = Modifier.size(16.dp), strokeWidth = 2.dp)
                            } else {
                                Text(
                                    text = agentThinkingLevelLabel(uiState.selectedThinkingLevel),
                                    style = MaterialTheme.typography.bodyMedium,
                                    color = TextMuted,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        },
                    )
                    SettingsGroupDivider()
                    SettingsRow(
                        title = "定时任务",
                        modifier = Modifier.testTag("settings.schedules"),
                        subtitle = "到点自动运行，已绑定飞书时同步推送",
                        showChevron = true,
                        onClick = onOpenSchedules,
                    )
                    SettingsGroupDivider()
                    SettingsRow(
                        title = "长期记忆",
                        modifier = Modifier.testTag("settings.memories"),
                        subtitle = "查看和管理 AI 记住的偏好与事实",
                        showChevron = true,
                        onClick = onOpenMemories,
                    )
                    SettingsGroupDivider()
                    SettingsRow(
                        title = "飞书绑定",
                        modifier = Modifier.testTag("settings.feishuBind"),
                        subtitle = "定时任务结果与远程协作走飞书",
                        showChevron = true,
                        onClick = {
                            viewModel.loadFeishuBind()
                            feishuSheetOpen = true
                        },
                        trailing = {
                            if (uiState.feishuLoading || uiState.feishuUnbinding) {
                                LoadingSpinner(
                                    modifier = Modifier.size(16.dp),
                                    strokeWidth = 2.dp,
                                )
                            } else {
                                Text(
                                    text = if (uiState.feishuBound) "已绑定" else "未绑定",
                                    style = MaterialTheme.typography.bodyMedium,
                                    color = if (uiState.feishuBound) Primary else TextMuted,
                                )
                            }
                        },
                    )
                }
                Text(
                    text = "可随时切换或添加桌面端、局域网直连或公网中继配对的 Tuka 实例。",
                    style = MaterialTheme.typography.bodySmall,
                    color = TextSubtle,
                    modifier = Modifier.padding(horizontal = SpacingXs),
                )
                if (uiState.targets.isNotEmpty() &&
                    (uiState.targetConnectionState == TukaConnectionState.OFFLINE ||
                        uiState.targetConnectionState == TukaConnectionState.AUTH_ERROR) &&
                    !uiState.targetConnectionMessage.isNullOrBlank()
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(SpacingXs),
                    ) {
                        NoticeBanner(
                            text = uiState.targetConnectionMessage.orEmpty(),
                            tone = BannerTone.Error,
                            modifier = Modifier.weight(1f),
                        )
                        TextButton(onClick = viewModel::retryActiveTarget) {
                            Text("重试")
                        }
                    }
                }
                if (!uiState.modelError.isNullOrBlank()) {
                    NoticeBanner(text = uiState.modelError.orEmpty(), tone = BannerTone.Error)
                }
                if (!uiState.feishuError.isNullOrBlank()) {
                    NoticeBanner(text = uiState.feishuError.orEmpty(), tone = BannerTone.Error)
                }
            }
        }

        item {
            Column(verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
                SettingsSectionLabel("首页")
                SettingsGroupCard {
                    SettingsRow(
                        title = "默认首页",
                        subtitle = "下次启动时优先展示的页面",
                        modifier = Modifier.testTag("settings.homeTab"),
                        showChevron = true,
                        onClick = { homeTabPickerOpen = true },
                        trailing = {
                            Text(
                                text = uiState.homeTab.label,
                                style = MaterialTheme.typography.bodyMedium,
                                color = TextMuted,
                            )
                        },
                    )
                }
            }
        }

        item {
            Column(verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
                SettingsSectionLabel("应用")
                SettingsGroupCard {
                    Column(modifier = Modifier.animateContentSize()) {
                        SettingsRow(
                            title = "当前版本",
                            modifier = Modifier.testTag("settings.currentVersion"),
                            trailing = {
                                Text(
                                    text = formatAppVersion(BuildConfig.VERSION_NAME, BuildConfig.VERSION_CODE.toLong()),
                                    style = MaterialTheme.typography.bodyMedium,
                                    color = if (BuildConfig.VERSION_NAME.contains("-alpha.")) Color(0xFFD97706) else TextMuted,
                                )
                            },
                        )
                        SettingsGroupDivider()
                        SettingsRow(
                            title = "更新通道",
                            modifier = Modifier.testTag("settings.updateChannel"),
                            subtitle = when {
                                waitingForStable -> "不降级，等新的稳定版发布后再更新"
                                uiState.updateChannel == UpdateChannel.Alpha -> "更新更频繁，可能不稳定"
                                else -> null
                            },
                            showChevron = true,
                            onClick = { updateChannelPickerOpen = true },
                            trailing = { Text(uiState.updateChannel.label, color = TextMuted, style = MaterialTheme.typography.bodyMedium) },
                        )
                        SettingsGroupDivider()
                        SettingsRow(
                            title = "检查更新",
                            modifier = Modifier.testTag("settings.checkUpdate"),
                            enabled = !uiState.checkingUpdate && !downloadingApk,
                            showChevron = updateTrailing == null && !uiState.checkingUpdate,
                            onClick = {
                                updateActionError = null
                                updateActionMessage = null
                                viewModel.checkUpdate()
                            },
                            trailing = {
                                if (uiState.checkingUpdate) {
                                    LoadingSpinner(
                                        modifier = Modifier.size(16.dp),
                                        strokeWidth = 2.dp,
                                    )
                                } else if (!updateTrailing.isNullOrBlank()) {
                                    Text(
                                        text = updateTrailing,
                                        modifier = Modifier.testTag("settings.updateStatus"),
                                        style = MaterialTheme.typography.bodyMedium,
                                        color = when {
                                            updateInfo?.hasUpdate != true -> TextMuted
                                            updateInfo.latestChannel == "alpha" -> Color(0xFFD97706)
                                            else -> Primary
                                        },
                                    )
                                }
                            },
                        )

                        val statusText = when {
                            !updateActionError.isNullOrBlank() -> updateActionError
                            !uiState.updateError.isNullOrBlank() -> uiState.updateError
                            !updateActionMessage.isNullOrBlank() -> updateActionMessage
                            else -> null
                        }
                        val statusTone = when {
                            !updateActionError.isNullOrBlank() || !uiState.updateError.isNullOrBlank() -> BannerTone.Error
                            else -> BannerTone.Info
                        }

                        if (downloadingApk || statusText != null || updateInfo?.hasUpdate == true) {
                            Column(
                                modifier = Modifier.padding(
                                    start = SpacingLg,
                                    end = SpacingLg,
                                    top = SpacingXs,
                                    bottom = SpacingLg,
                                ),
                                verticalArrangement = Arrangement.spacedBy(SpacingMd),
                            ) {
                                if (downloadingApk) {
                                    val progress = if (downloadTotalBytes > 0L) {
                                        (downloadedBytes.toFloat() / downloadTotalBytes.toFloat()).coerceIn(0f, 1f)
                                    } else {
                                        0f
                                    }
                                    if (downloadTotalBytes > 0L) {
                                        LinearProgressIndicator(
                                            progress = { progress },
                                            modifier = Modifier
                                                .fillMaxWidth()
                                                .height(6.dp)
                                                .clip(RoundedCornerShape(99.dp)),
                                        )
                                    } else {
                                        LinearProgressIndicator(
                                            modifier = Modifier
                                                .fillMaxWidth()
                                                .height(6.dp)
                                                .clip(RoundedCornerShape(99.dp)),
                                        )
                                    }
                                    Text(
                                        text = buildDownloadProgressText(downloadedBytes, downloadTotalBytes),
                                        style = MaterialTheme.typography.bodySmall,
                                        color = TextMuted,
                                    )
                                } else if (statusText != null) {
                                    NoticeBanner(text = statusText, tone = statusTone)
                                }

                                if (updateInfo != null && updateInfo.hasUpdate) {
                                    Button(
                                        modifier = Modifier
                                            .fillMaxWidth()
                                            .height(44.dp)
                                            .testTag("settings.downloadInstall"),
                                        onClick = { startDownloadAndInstall(updateInfo) },
                                        enabled = !downloadingApk,
                                        contentPadding = PaddingValues(horizontal = SpacingMd),
                                    ) {
                                        Text(
                                            text = when {
                                                updateInfo.apkAsset == null -> "打开更新说明"
                                                downloadingApk -> {
                                                    val percent = if (downloadTotalBytes > 0) {
                                                        ((downloadedBytes * 100.0) / downloadTotalBytes).roundToInt()
                                                    } else {
                                                        0
                                                    }
                                                    "下载中 ${percent.coerceIn(0, 100)}%"
                                                }
                                                else -> "下载并安装（${formatBytes(updateInfo.apkAsset.size)}）"
                                            },
                                            style = MaterialTheme.typography.bodyMedium,
                                        )
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if (updateChannelPickerOpen) {
        var chosen by remember(uiState.updateChannel) { mutableStateOf(uiState.updateChannel) }
        AlertDialog(
            onDismissRequest = { updateChannelPickerOpen = false },
            title = { Text("选择更新通道") },
            text = {
                Column(Modifier.selectableGroup()) {
                    UpdateChannel.entries.forEach { channel ->
                        Row(
                            modifier = Modifier.fillMaxWidth()
                                .testTag("settings.updateChannel.${channel.key}")
                                .selectable(chosen == channel, role = Role.RadioButton) { chosen = channel }
                                .padding(vertical = SpacingSm),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Column(Modifier.weight(1f)) {
                                Text(channel.label, style = MaterialTheme.typography.titleSmall)
                                Text(channel.description, style = MaterialTheme.typography.bodySmall, color = TextMuted)
                            }
                            RadioButton(selected = chosen == channel, onClick = null)
                        }
                    }
                }
            },
            confirmButton = {
                TextButton(modifier = Modifier.testTag("settings.updateChannel.confirm"), onClick = {
                    if (chosen != uiState.updateChannel) {
                        downloadJob?.cancel()
                        apkUpdater.cancelUpdate()
                        downloadingApk = false
                        updateActionError = null
                        updateActionMessage = null
                        viewModel.setUpdateChannel(chosen)
                    }
                    updateChannelPickerOpen = false
                }) { Text("确定") }
            },
            dismissButton = { TextButton(onClick = { updateChannelPickerOpen = false }) { Text("取消") } },
        )
    }

    if (homeTabPickerOpen) {
        HomeTabSheet(
            selectedTab = uiState.homeTab,
            onSelectTab = viewModel::setHomeTab,
            onDismiss = { homeTabPickerOpen = false },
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

    if (modelPickerOpen) {
        DefaultModelSheet(
            selectedModel = uiState.defaultModel,
            models = uiState.availableModels,
            modelNames = uiState.modelNames,
            onSelectModel = viewModel::setDefaultModel,
            onDismiss = { modelPickerOpen = false },
        )
    }

    if (chatModelPickerOpen) {
        val optionRows = buildList {
            if (uiState.modelCatalog?.models.isNullOrEmpty() != false) {
                if (uiState.selectedChatModelId.isNotBlank()) {
                    add(PickerOption(uiState.selectedChatModelId, uiState.selectedChatModelId))
                }
            } else {
                uiState.modelCatalog?.models?.forEach { option ->
                    val hasDistinctName = option.name.isNotBlank() && option.name != option.id
                    val sub = buildList {
                        if (hasDistinctName) add(option.id)
                        if (option.defaultThinking.isNotBlank()) {
                            val inferredSuffix = if (option.inferred) "（推断）" else ""
                            add("${agentThinkingLevelLabel(option.defaultThinking, option)}$inferredSuffix")
                        }
                    }.joinToString(" · ")
                    add(
                        PickerOption(
                            key = option.id,
                            label = if (hasDistinctName) option.name else option.id,
                            subtitle = sub,
                        ),
                    )
                }
            }
            if (isEmpty()) add(PickerOption("", "跟随默认"))
        }
        OptionPickerSheet(
            title = "选择具体模型",
            subtitle = "写入当前 Tuka 实例全局配置，已有会话不受影响",
            options = optionRows,
            selectedKey = uiState.selectedChatModelId,
            loading = uiState.catalogLoading,
            error = uiState.catalogError,
            testTag = "settings.chatModelSheet",
            onSelect = { id ->
                chatModelPickerOpen = false
                viewModel.setChatModel(id)
            },
            onDismiss = { chatModelPickerOpen = false },
        )
    }

    if (thinkingPickerOpen) {
        val selectedOption = uiState.modelCatalog?.models?.firstOrNull { it.id == uiState.selectedChatModelId }
        val levels = buildList {
            addAll(
                selectedOption?.thinkingLevels
                    ?: uiState.defaultChatModel?.thinkingLevels.orEmpty(),
            )
            if (uiState.defaultModel != "deepseek") add("auto")
            if (isEmpty()) add("high")
        }.distinct()
        OptionPickerSheet(
            title = "选择思考强度",
            subtitle = "写入当前 Tuka 实例全局配置，仅对新对话及未覆盖会话生效",
            options = levels.map { level -> PickerOption(level, agentThinkingLevelLabel(level, selectedOption) + if (level != "auto" && selectedOption?.inferred == true) "（推断）" else "") },
            selectedKey = uiState.selectedThinkingLevel,
            testTag = "settings.thinkingSheet",
            onSelect = { level ->
                thinkingPickerOpen = false
                viewModel.setThinkingLevel(level)
            },
            onDismiss = { thinkingPickerOpen = false },
        )
    }

    if (feishuSheetOpen) {
        FeishuBindSheet(
            bound = uiState.feishuBound,
            openId = uiState.feishuOpenId,
            boundAt = uiState.feishuBoundAt,
            loading = uiState.feishuLoading,
            unbinding = uiState.feishuUnbinding,
            error = uiState.feishuError,
            onUnbind = { unbindFeishuOpen = true },
            onDismiss = { feishuSheetOpen = false },
        )
    }

    if (logoutConfirmOpen) {
        AlertDialog(
            onDismissRequest = { logoutConfirmOpen = false },
            modifier = Modifier.semantics { testTagsAsResourceId = true },
            title = { Text("退出登录？") },
            text = { Text("退出后需要重新输入账号密码登录，才能查看实时持仓与 AI 助手。") },
            confirmButton = {
                TextButton(
                    onClick = {
                        logoutConfirmOpen = false
                        viewModel.logout()
                    },
                    modifier = Modifier.testTag("settings.logoutConfirm"),
                ) { Text("退出登录", color = Danger) }
            },
            dismissButton = {
                TextButton(onClick = { logoutConfirmOpen = false }) { Text("取消") }
            },
        )
    }

    if (unbindFeishuOpen) {
        AlertDialog(
            onDismissRequest = { unbindFeishuOpen = false },
            title = { Text("解除飞书绑定？") },
            text = {
                Text("解除后，飞书对话将无法使用当前账号的自定义技能。可随时在飞书私聊发送 /bind 重新绑定。")
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        unbindFeishuOpen = false
                        viewModel.unbindFeishu()
                    },
                    modifier = Modifier.testTag("settings.feishuUnbindConfirm"),
                ) { Text("解除绑定", color = Danger) }
            },
            dismissButton = {
                TextButton(onClick = { unbindFeishuOpen = false }) { Text("取消") }
            },
        )
    }
}

@Composable
private fun SettingsSectionLabel(text: String) {
    Text(
        text = text,
        style = MaterialTheme.typography.labelLarge,
        color = TextSubtle,
        fontWeight = FontWeight.Medium,
        modifier = Modifier.padding(start = SpacingXs, bottom = 2.dp),
    )
}

@Composable
private fun SettingsGroupCard(content: @Composable ColumnScope.() -> Unit) {
    SectionCard(contentPadding = 0.dp) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(CardCornerRadius)),
            content = content,
        )
    }
}

@Composable
private fun SettingsGroupDivider() {
    HorizontalDivider(
        modifier = Modifier.padding(start = SpacingLg),
        color = Border,
        thickness = 1.dp,
    )
}

@Composable
private fun SettingsRow(
    title: String,
    modifier: Modifier = Modifier,
    subtitle: String? = null,
    titleColor: Color = TextPrimary,
    enabled: Boolean = true,
    showChevron: Boolean = false,
    onClick: (() -> Unit)? = null,
    trailing: @Composable (() -> Unit)? = null,
) {
    Row(
        modifier = modifier
            .fillMaxWidth()
            .then(
                if (onClick != null) {
                    Modifier.clickable(enabled = enabled, onClick = onClick)
                } else {
                    Modifier
                },
            )
            .padding(horizontal = SpacingLg, vertical = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(SpacingMd),
    ) {
        Column(modifier = Modifier.weight(1f)) {
            Text(
                text = title,
                style = MaterialTheme.typography.bodyLarge,
                color = titleColor,
                fontWeight = FontWeight.Medium,
            )
            if (!subtitle.isNullOrBlank()) {
                Text(
                    text = subtitle,
                    style = MaterialTheme.typography.bodySmall,
                    color = TextMuted,
                )
            }
        }
        if (trailing != null) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(SpacingSm),
            ) {
                trailing()
            }
        }
        if (showChevron) {
            Icon(
                imageVector = Icons.AutoMirrored.Filled.KeyboardArrowRight,
                contentDescription = null,
                tint = TextSubtle,
                modifier = Modifier.size(20.dp),
            )
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class, ExperimentalComposeUiApi::class)
@Composable
private fun HomeTabSheet(
    selectedTab: HomeTab,
    onSelectTab: (HomeTab) -> Unit,
    onDismiss: () -> Unit,
) {
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = Card,
        contentWindowInsets = { WindowInsets.statusBars },
        modifier = Modifier
            .semantics { testTagsAsResourceId = true }
            .testTag("settings.homeTabSheet"),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .verticalScroll(rememberScrollState()),
        ) {
            Text(
                text = "选择默认首页",
                style = MaterialTheme.typography.titleMedium,
                color = TextPrimary,
                fontWeight = FontWeight.SemiBold,
                modifier = Modifier.padding(horizontal = SpacingXl),
            )
            Text(
                text = "下次启动时生效",
                style = MaterialTheme.typography.bodySmall,
                color = TextSubtle,
                modifier = Modifier.padding(horizontal = SpacingXl, vertical = SpacingXs),
            )
            Column(modifier = Modifier.selectableGroup()) {
                HomeTab.entries.forEach { tab ->
                    val selected = tab == selectedTab
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = SpacingMd)
                            .clip(RoundedCornerShape(12.dp))
                            .background(if (selected) PrimaryContainer.copy(alpha = 0.7f) else Color.Transparent)
                            .selectable(
                                selected = selected,
                                role = Role.RadioButton,
                                onClick = {
                                    onSelectTab(tab)
                                    onDismiss()
                                },
                            )
                            .testTag("settings.homeTabOption.${tab.route}")
                            .padding(horizontal = SpacingMd, vertical = 12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = tab.label,
                            modifier = Modifier.weight(1f),
                            style = MaterialTheme.typography.bodyLarge,
                            color = if (selected) Primary else TextPrimary,
                        )
                        RadioButton(selected = selected, onClick = null)
                    }
                }
            }
            Spacer(modifier = Modifier.height(SpacingXl))
        }
    }
}

private data class PickerOption(
    val key: String,
    val label: String,
    val subtitle: String = "",
)

@OptIn(ExperimentalMaterial3Api::class, ExperimentalComposeUiApi::class)
@Composable
private fun OptionPickerSheet(
    title: String,
    subtitle: String,
    options: List<PickerOption>,
    selectedKey: String,
    loading: Boolean = false,
    error: String? = null,
    testTag: String,
    onSelect: (String) -> Unit,
    onDismiss: () -> Unit,
) {
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = Card,
        contentWindowInsets = { WindowInsets.statusBars },
        modifier = Modifier
            .semantics { testTagsAsResourceId = true }
            .testTag(testTag),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .verticalScroll(rememberScrollState()),
        ) {
            Text(
                text = title,
                style = MaterialTheme.typography.titleMedium,
                color = TextPrimary,
                fontWeight = FontWeight.SemiBold,
                modifier = Modifier.padding(horizontal = SpacingXl),
            )
            Text(
                text = subtitle,
                style = MaterialTheme.typography.bodySmall,
                color = TextSubtle,
                modifier = Modifier.padding(horizontal = SpacingXl, vertical = SpacingXs),
            )
            Spacer(modifier = Modifier.height(SpacingSm))
            if (loading) {
                Row(
                    modifier = Modifier.padding(horizontal = SpacingXl, vertical = SpacingSm),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(SpacingSm),
                ) {
                    LoadingSpinner(modifier = Modifier.size(16.dp), strokeWidth = 2.dp)
                    Text("加载中…", style = MaterialTheme.typography.bodySmall, color = TextSubtle)
                }
            }
            if (!error.isNullOrBlank() && !loading) {
                Text(
                    text = error,
                    style = MaterialTheme.typography.bodySmall,
                    color = Danger,
                    modifier = Modifier.padding(horizontal = SpacingXl, vertical = SpacingXs),
                )
            }
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = SpacingMd),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                options.forEach { option ->
                    val selected = option.key == selectedKey
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(12.dp))
                            .background(if (selected) PrimaryContainer.copy(alpha = 0.7f) else Color.Transparent)
                            .clickable { onSelect(option.key) }
                            .padding(horizontal = SpacingMd, vertical = 12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = option.label,
                                style = MaterialTheme.typography.bodyLarge,
                                color = if (selected) Primary else TextPrimary,
                                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            if (option.subtitle.isNotBlank()) {
                                Text(
                                    text = option.subtitle,
                                    style = MaterialTheme.typography.bodySmall,
                                    color = TextSubtle,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        }
                        if (selected) {
                            Icon(
                                imageVector = Icons.Default.Check,
                                contentDescription = null,
                                tint = Primary,
                                modifier = Modifier.size(20.dp),
                            )
                        }
                    }
                }
            }
            Spacer(modifier = Modifier.height(SpacingXl))
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class, ExperimentalComposeUiApi::class)
@Composable
private fun DefaultModelSheet(
    selectedModel: String,
    models: List<String>,
    modelNames: Map<String, String>,
    onSelectModel: (String) -> Unit,
    onDismiss: () -> Unit,
) {
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
        containerColor = Card,
        contentWindowInsets = { WindowInsets.statusBars },
        modifier = Modifier
            .semantics { testTagsAsResourceId = true }
            .testTag("settings.modelSheet"),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .verticalScroll(rememberScrollState()),
        ) {
            Text(
                text = "选择默认模型",
                style = MaterialTheme.typography.titleMedium,
                color = TextPrimary,
                fontWeight = FontWeight.SemiBold,
                modifier = Modifier.padding(horizontal = SpacingXl),
            )
            Text(
                text = "写入当前 Tuka 实例全局配置，仅对新对话生效",
                style = MaterialTheme.typography.bodySmall,
                color = TextSubtle,
                modifier = Modifier.padding(horizontal = SpacingXl, vertical = SpacingXs),
            )
            Spacer(modifier = Modifier.height(SpacingSm))
            models.forEach { model ->
                val selected = model == selectedModel
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(horizontal = SpacingMd)
                        .clip(RoundedCornerShape(12.dp))
                        .background(if (selected) PrimaryContainer.copy(alpha = 0.7f) else Color.Transparent)
                        .clickable {
                            onDismiss()
                            onSelectModel(model)
                        }
                        .testTag("settings.modelOption.$model")
                        .padding(horizontal = SpacingMd, vertical = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Icon(
                        painter = painterResource(agentModelIcon(model)),
                        contentDescription = null,
                        tint = agentModelIconTint(model),
                        modifier = Modifier.size(22.dp),
                    )
                    Spacer(modifier = Modifier.width(SpacingMd))
                    Column(modifier = Modifier.weight(1f)) {
                        Text(
                            text = modelNames[model] ?: agentModelLabel(model),
                            style = MaterialTheme.typography.bodyLarge,
                            color = if (selected) Primary else TextPrimary,
                            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
                        )
                        val subtitle = agentModelSubtitle(model)
                        if (subtitle.isNotEmpty()) {
                            Text(
                                text = subtitle,
                                style = MaterialTheme.typography.bodySmall,
                                color = TextSubtle,
                            )
                        }
                    }
                    if (selected) {
                        Icon(
                            imageVector = Icons.Default.Check,
                            contentDescription = null,
                            tint = Primary,
                            modifier = Modifier.size(20.dp),
                        )
                    }
                }
            }
            Spacer(modifier = Modifier.height(SpacingXl))
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun FeishuBindSheet(
    bound: Boolean,
    openId: String?,
    boundAt: String?,
    loading: Boolean,
    unbinding: Boolean,
    error: String?,
    onUnbind: () -> Unit,
    onDismiss: () -> Unit,
) {
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    var contentHeightPx by remember { mutableIntStateOf(0) }
    SyncExpandedBottomSheetOnHeightChange(
        sheetState = sheetState,
        contentHeightPx = contentHeightPx,
    )
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = Card,
        contentWindowInsets = { WindowInsets.statusBars },
        modifier = Modifier.testTag("settings.feishuSheet"),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .onSizeChanged { contentHeightPx = it.height }
                .navigationBarsPadding()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = SpacingXl),
        ) {
            Text(
                text = "飞书绑定",
                style = MaterialTheme.typography.titleMedium,
                color = TextPrimary,
                fontWeight = FontWeight.SemiBold,
            )
            Text(
                text = "绑定后，飞书私聊机器人将使用当前账号的自定义技能",
                style = MaterialTheme.typography.bodySmall,
                color = TextSubtle,
                modifier = Modifier.padding(top = SpacingXs),
            )
            Spacer(modifier = Modifier.height(SpacingLg))

            when {
                loading -> {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(vertical = SpacingXl),
                        horizontalArrangement = Arrangement.Center,
                    ) {
                        LoadingSpinner(
                            modifier = Modifier.size(22.dp),
                            strokeWidth = 2.dp,
                        )
                    }
                }
                bound -> {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(12.dp))
                            .background(PrimaryContainer.copy(alpha = 0.4f))
                            .padding(SpacingLg),
                        verticalArrangement = Arrangement.spacedBy(SpacingSm),
                    ) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(SpacingSm),
                        ) {
                            Box(
                                modifier = Modifier
                                    .size(22.dp)
                                    .background(Primary, CircleShape),
                                contentAlignment = Alignment.Center,
                            ) {
                                Icon(
                                    imageVector = Icons.Default.Check,
                                    contentDescription = null,
                                    tint = Color.White,
                                    modifier = Modifier.size(14.dp),
                                )
                            }
                            Text(
                                text = "已绑定飞书账号",
                                style = MaterialTheme.typography.bodyLarge,
                                color = TextPrimary,
                                fontWeight = FontWeight.Medium,
                            )
                        }
                        if (!openId.isNullOrBlank()) {
                            Column(modifier = Modifier.padding(top = SpacingXs)) {
                                Text(
                                    text = "Open ID",
                                    style = MaterialTheme.typography.labelMedium,
                                    color = TextSubtle,
                                )
                                Text(
                                    text = openId,
                                    style = MaterialTheme.typography.bodyMedium.copy(
                                        fontFamily = FontFamily.Monospace,
                                    ),
                                    color = TextPrimary,
                                    modifier = Modifier.padding(top = 2.dp),
                                )
                            }
                        }
                        formatFeishuBoundAt(boundAt)?.let { time ->
                            Column {
                                Text(
                                    text = "绑定时间",
                                    style = MaterialTheme.typography.labelMedium,
                                    color = TextSubtle,
                                )
                                Text(
                                    text = time,
                                    style = MaterialTheme.typography.bodyMedium,
                                    color = TextPrimary,
                                    modifier = Modifier.padding(top = 2.dp),
                                )
                            }
                        }
                    }
                    Spacer(modifier = Modifier.height(SpacingLg))
                    OutlinedButton(
                        onClick = onUnbind,
                        enabled = !unbinding,
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(44.dp)
                            .testTag("settings.feishuUnbind"),
                        colors = ButtonDefaults.outlinedButtonColors(contentColor = Danger),
                        border = BorderStroke(1.dp, DangerBorder),
                    ) {
                        if (unbinding) {
                            LoadingSpinner(
                                modifier = Modifier.size(16.dp),
                                strokeWidth = 2.dp,
                                color = Danger,
                            )
                            Spacer(modifier = Modifier.width(SpacingSm))
                        }
                        Text(
                            text = if (unbinding) "解绑中…" else "解除绑定",
                            style = MaterialTheme.typography.bodyMedium,
                        )
                    }
                }
                else -> {
                    Column(verticalArrangement = Arrangement.spacedBy(SpacingMd)) {
                        FeishuBindStep(1, "在飞书中私聊机器人，发送 /bind")
                        FeishuBindStep(2, "打开返回的链接，登录当前账号完成确认")
                        FeishuBindStep(3, "回到这里重新打开，即可看到绑定状态")
                    }
                }
            }

            if (!error.isNullOrBlank()) {
                Spacer(modifier = Modifier.height(SpacingMd))
                NoticeBanner(text = error, tone = BannerTone.Error)
            }
            Spacer(modifier = Modifier.height(SpacingXl))
        }
    }
}

@Composable
private fun FeishuBindStep(index: Int, text: String) {
    Row(
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(SpacingMd),
    ) {
        Box(
            modifier = Modifier
                .size(22.dp)
                .background(PrimaryContainer, CircleShape),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                text = index.toString(),
                style = MaterialTheme.typography.labelMedium,
                color = Primary,
                fontWeight = FontWeight.SemiBold,
            )
        }
        Text(
            text = text,
            style = MaterialTheme.typography.bodyMedium,
            color = TextPrimary,
        )
    }
}

/** RFC3339 → 本地时区 "yyyy-MM-dd HH:mm"；解析失败时不展示。 */
private fun formatFeishuBoundAt(raw: String?): String? {
    if (raw.isNullOrBlank()) return null
    return runCatching {
        java.time.OffsetDateTime.parse(raw)
            .atZoneSameInstant(java.time.ZoneId.systemDefault())
            .format(java.time.format.DateTimeFormatter.ofPattern("yyyy-MM-dd HH:mm"))
    }.getOrNull()
}

private fun avatarGlyph(name: String): String {
    val glyph = name.trim().firstOrNull { !it.isWhitespace() } ?: return "?"
    return glyph.uppercaseChar().toString()
}

private fun formatAppVersion(versionName: String, versionCode: Long?): String {
    return if (versionCode != null && versionCode > 0L) {
        "$versionName ($versionCode)"
    } else {
        versionName
    }
}

private fun buildDownloadProgressText(downloadedBytes: Long, totalBytes: Long): String {
    return if (totalBytes > 0L) {
        val percent = ((downloadedBytes * 100.0) / totalBytes).roundToInt().coerceIn(0, 100)
        "下载中：${formatBytes(downloadedBytes)} / ${formatBytes(totalBytes)}（${percent}%）"
    } else {
        "下载中：${formatBytes(downloadedBytes)}"
    }
}
