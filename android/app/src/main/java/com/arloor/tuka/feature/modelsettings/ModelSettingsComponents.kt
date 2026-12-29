@file:OptIn(ExperimentalMaterial3Api::class, ExperimentalComposeUiApi::class, ExperimentalMaterialApi::class)

package com.arloor.tuka.feature.modelsettings

import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.delay
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.ExperimentalMaterialApi
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.*
import androidx.compose.material.pullrefresh.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.*
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.arloor.tuka.core.agent.agentModelIcon
import com.arloor.tuka.ui.*
import com.arloor.tuka.ui.Card

internal fun Modifier.tag(id: String) = testTag("modelSettings.$id")
internal fun Modifier.tagRoot(id: String) = semantics { testTagsAsResourceId = true }.tag(id)

@Composable
internal fun Hint(text: String, color: Color = TextMuted, modifier: Modifier = Modifier) {
    Text(text, modifier, style = MaterialTheme.typography.bodySmall, color = color)
}

@Composable
internal fun Heading(text: String, modifier: Modifier = Modifier) {
    Text(text, modifier, style = MaterialTheme.typography.titleSmall, color = TextPrimary)
}

@Composable
internal fun Badge(text: String, color: Color = TextMuted) {
    val bg = when (color) {
        Success -> SuccessBg
        Warning -> WarningBg
        else -> color.copy(alpha = 0.11f)
    }
    Hint(text, color, Modifier.background(bg, RoundedCornerShape(12.dp)).padding(horizontal = 8.dp, vertical = 4.dp))
}

@Composable
internal fun Panel(
    id: String, warning: Boolean = false, active: Boolean = false,
    onClick: (() -> Unit)? = null, content: @Composable ColumnScope.() -> Unit,
) {
    val shape = RoundedCornerShape(16.dp)
    val bg = if (warning) WarningBg else if (active) SuccessBg else Card
    val border = if (warning) WarningBorder else if (active) Success else Border
    Column(
        Modifier.fillMaxWidth().clip(shape).background(bg).border(1.dp, border, shape).tag(id)
            .then(if (onClick == null) Modifier else Modifier.clickable(onClick = onClick)).padding(SpacingLg),
        verticalArrangement = Arrangement.spacedBy(SpacingSm), content = content,
    )
}

@Composable
internal fun Action(id: String, title: String, enabled: Boolean = true, color: Color = Primary, click: () -> Unit) {
    TextButton(click, modifier = Modifier.tag(id), enabled = enabled,
        colors = ButtonDefaults.textButtonColors(contentColor = color)) { Text(title) }
}

@Composable
internal fun Logo(id: String) {
    Icon(painterResource(agentModelIcon(id)), null, Modifier.size(24.dp), tint = agentModelIconTint(id))
}

@Composable
internal fun Item(
    id: String, title: String, subtitle: String = "", logo: String? = null,
    enabled: Boolean = true, selected: Boolean = false, badge: String = "", color: Color = TextMuted,
    chevron: Boolean = true, expanded: Boolean? = null, singleLineSubtitle: Boolean = false,
    click: () -> Unit,
) {
    Row(Modifier.fillMaxWidth().tag(id).clickable(enabled = enabled, onClick = click)
        .heightIn(min = 48.dp).padding(vertical = 6.dp), verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(SpacingSm)) {
        if (logo != null) Logo(logo)
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
            Text(title, style = MaterialTheme.typography.titleSmall, color = if (enabled) TextPrimary else TextSubtle,
                maxLines = 1, overflow = TextOverflow.Ellipsis)
            if (subtitle.isNotBlank()) Text(
                subtitle,
                style = MaterialTheme.typography.bodySmall,
                color = TextMuted,
                maxLines = if (singleLineSubtitle) 1 else Int.MAX_VALUE,
                overflow = if (singleLineSubtitle) TextOverflow.Ellipsis else TextOverflow.Clip,
            )
        }
        if (badge.isNotBlank()) Badge(badge, color)
        when {
            selected -> Icon(Icons.Default.Check, "已选", tint = Primary)
            expanded != null -> Icon(if (expanded) Icons.Default.ExpandLess else Icons.Default.ExpandMore, null, tint = TextSubtle)
            chevron && enabled -> Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, null, tint = TextSubtle)
        }
    }
}

@Composable
internal fun Toggle(id: String, title: String, checked: Boolean, enabled: Boolean = true, change: (Boolean) -> Unit) {
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        Heading(title, Modifier.weight(1f))
        Switch(checked, change, modifier = Modifier.tag(id), enabled = enabled)
    }
}

@Composable
internal fun Field(
    id: String, label: String, value: String, hint: String = "", number: Boolean = false,
    secret: Boolean = false, readonly: Boolean = false, error: String? = null,
    change: (String) -> Unit,
) {
    var visible by remember { mutableStateOf(false) }
    OutlinedTextField(
        value, change, modifier = Modifier.fillMaxWidth().tag(id), label = { Text(label) },
        singleLine = true, readOnly = readonly, placeholder = { Text(hint) },
        isError = error != null,
        textStyle = if (readonly) MaterialTheme.typography.bodyMedium.copy(fontFamily = FontFamily.Monospace)
            else MaterialTheme.typography.bodyMedium,
        keyboardOptions = KeyboardOptions(keyboardType = when {
            number -> KeyboardType.Number
            secret -> KeyboardType.Password
            else -> KeyboardType.Text
        }),
        visualTransformation = if (secret && !visible) PasswordVisualTransformation() else VisualTransformation.None,
        trailingIcon = if (!secret) null else ({
            IconButton({ visible = !visible }, Modifier.tag("$id.visibility")) {
                Icon(if (visible) Icons.Default.VisibilityOff else Icons.Default.Visibility, if (visible) "隐藏密钥" else "显示密钥")
            }
        }),
    )
    if (error != null) Hint(error, Danger)
}

@Composable
internal fun Confirm(
    id: String, title: String, message: String, confirm: String, dismiss: () -> Unit,
    danger: Boolean = false, accept: () -> Unit,
) {
    AlertDialog(
        onDismissRequest = dismiss, modifier = Modifier.tagRoot(id), title = { Text(title) },
        text = { Text(message, Modifier.verticalScroll(rememberScrollState())) },
        confirmButton = { Action("$id.confirm", confirm, color = if (danger) Danger else Primary, click = accept) },
        dismissButton = { Action("$id.cancel", "取消", click = dismiss) },
    )
}

@Composable
internal fun Sheet(id: String, title: String, close: () -> Unit, full: Boolean = false, content: @Composable ColumnScope.() -> Unit) {
    val sheet = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    var height by remember { mutableIntStateOf(0) }
    SyncExpandedBottomSheetOnHeightChange(sheet, height, close)
    ModalBottomSheet(onDismissRequest = close, sheetState = sheet, containerColor = Card,
        modifier = Modifier.tagRoot(id)) {
        Column(Modifier.fillMaxWidth().then(if (full) Modifier.fillMaxHeight() else Modifier.verticalScroll(rememberScrollState()))
            .onSizeChanged { height = it.height }.imePadding().navigationBarsPadding().padding(SpacingLg),
            verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
            Text(title, style = MaterialTheme.typography.titleMedium, color = TextPrimary)
            content()
        }
    }
}

@Composable
internal fun SettingsPage(
    id: String, title: String, vm: ModelSettingsViewModel, state: ModelSettingsState, back: () -> Unit,
    dirty: Boolean = false, valid: Boolean = true, undo: () -> Unit = {}, save: () -> Unit = {},
    preview: String? = null, actions: @Composable RowScope.() -> Unit = {},
    content: @Composable ColumnScope.() -> Unit,
) {
    var discard by remember { mutableStateOf(false) }
    val leave = { if (dirty) discard = true else back() }
    BackHandler(dirty || state.saving) { if (!state.saving) leave() }
    val lifecycle = LocalLifecycleOwner.current
    LaunchedEffect(lifecycle) {
        lifecycle.lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            vm.refreshUsage(30_000)
            while (true) {
                delay(300_000)
                vm.refreshUsage(300_000)
            }
        }
    }
    val hub = id == "hub"
    val pull = rememberPullRefreshState(state.loading, vm::refresh)
    Column(Modifier.fillMaxSize().tagRoot(id).background(Background).statusBarsPadding().navigationBarsPadding().imePadding()) {
        PageTopBar(title, { if (!state.saving) leave() }, backTestTag = "modelSettings.$id.back", actions = actions)
        Box(Modifier.weight(1f).fillMaxWidth().then(if (hub) Modifier.pullRefresh(pull, enabled = !state.saving) else Modifier)) {
            Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(PageHorizontalPadding),
                verticalArrangement = Arrangement.spacedBy(SpacingMd)) {
                if (state.notice != null) NoticeBanner(state.notice, BannerTone.Info, Modifier.tag("notice"))
                content()
            }
            if (hub) PullRefreshIndicator(state.loading, pull, Modifier.align(Alignment.TopCenter))
        }
        if (preview != null) Hint(preview, Warning, Modifier.fillMaxWidth().background(WarningBg).padding(SpacingMd))
        if (dirty) {
            HorizontalDivider(color = Border)
            Row(Modifier.fillMaxWidth().background(Card).padding(horizontal = SpacingMd, vertical = SpacingSm),
                verticalAlignment = Alignment.CenterVertically) {
                Hint("未保存更改", Warning, Modifier.weight(1f))
                Action("undo", "撤销", !state.saving, click = undo)
                Button(save, Modifier.tag("save"), enabled = !state.saving && valid) { Text("保存并生效") }
            }
        }
    }
    if (state.saving) {
        androidx.compose.ui.window.Dialog(
            onDismissRequest = {},
            properties = androidx.compose.ui.window.DialogProperties(dismissOnBackPress = false, dismissOnClickOutside = false),
        ) {
            Surface(Modifier.tagRoot("saving"), shape = RoundedCornerShape(16.dp), color = Card) {
                Row(Modifier.padding(SpacingLg), horizontalArrangement = Arrangement.spacedBy(SpacingMd),
                    verticalAlignment = Alignment.CenterVertically) {
                    LoadingSpinner(Modifier.size(20.dp))
                    Heading("正在保存…")
                }
            }
        }
    }
    if (discard) Confirm("discard", "放弃未保存的更改？", "离开后将丢失本页修改。", "放弃", { discard = false }, true, back)
    if (state.conflict) Confirm("conflict", "配置已变化", "桌面端或其他设备已修改配置，刷新将放弃本页草稿。",
        "刷新最新配置", vm::dismiss, accept = vm::refresh)
    else if (state.error != null && (!hub || state.settings != null || state.runtime.models.isNotEmpty())) {
        AlertDialog(onDismissRequest = vm::dismiss, modifier = Modifier.tagRoot("error"),
            text = { Text(state.error) }, confirmButton = { Action("error.close", "知道了", click = vm::dismiss) })
    }
}
