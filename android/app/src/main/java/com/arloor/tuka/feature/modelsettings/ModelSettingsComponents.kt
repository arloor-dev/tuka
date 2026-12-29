@file:OptIn(ExperimentalMaterial3Api::class, ExperimentalComposeUiApi::class, ExperimentalMaterialApi::class)

package com.arloor.tuka.feature.modelsettings

import androidx.activity.compose.BackHandler
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.tween
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.foundation.*
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.ExperimentalMaterialApi
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.*
import androidx.compose.material.icons.outlined.Info
import androidx.compose.material.icons.outlined.WarningAmber
import androidx.compose.material.pullrefresh.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.*
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import com.arloor.tuka.core.agent.agentModelIcon
import com.arloor.tuka.ui.*
import com.arloor.tuka.ui.Card
import kotlinx.coroutines.delay

internal fun Modifier.tag(id: String) = testTag("modelSettings.$id")
internal fun Modifier.tagRoot(id: String) = semantics { testTagsAsResourceId = true }.tag(id)

@Composable
internal fun SectionLabel(text: String, modifier: Modifier = Modifier) {
    Text(
        text = text,
        style = MaterialTheme.typography.labelLarge,
        color = TextSubtle,
        fontWeight = FontWeight.Medium,
        modifier = modifier.padding(start = SpacingXs),
    )
}

@Composable
internal fun Hint(text: String, color: Color = TextMuted, modifier: Modifier = Modifier) {
    Text(text, modifier, style = MaterialTheme.typography.bodySmall, color = color)
}

@Composable
internal fun Heading(text: String, modifier: Modifier = Modifier) {
    Text(text, modifier, style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.SemiBold, color = TextPrimary)
}

@Composable
internal fun StatusDot(color: Color, size: Dp = 7.dp, modifier: Modifier = Modifier) {
    Box(modifier.size(size).clip(CircleShape).background(color))
}

@Composable
internal fun Badge(text: String, color: Color = TextMuted, showDot: Boolean = false) {
    val shape = RoundedCornerShape(999.dp)
    val bg = when (color) {
        Success -> Success.copy(alpha = 0.13f)
        Warning -> Warning.copy(alpha = 0.14f)
        Danger -> Danger.copy(alpha = 0.13f)
        Primary -> Primary.copy(alpha = 0.12f)
        else -> CardVariant
    }
    val border = when (color) {
        Success -> Success.copy(alpha = 0.30f)
        Warning -> Warning.copy(alpha = 0.32f)
        Danger -> Danger.copy(alpha = 0.28f)
        Primary -> Primary.copy(alpha = 0.26f)
        else -> Border.copy(alpha = 0.7f)
    }
    Row(
        modifier = Modifier.clip(shape).background(bg).border(0.75.dp, border, shape)
            .padding(horizontal = 8.dp, vertical = 3.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(5.dp),
    ) {
        if (showDot) StatusDot(color, size = 6.dp)
        Text(
            text = text,
            style = MaterialTheme.typography.labelSmall,
            fontWeight = FontWeight.Medium,
            color = color,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

@Composable
internal fun BrandBadge(id: String, size: Dp = 36.dp, iconSize: Dp = 20.dp) {
    val shape = RoundedCornerShape(10.dp)
    Box(
        modifier = Modifier.size(size).clip(shape).background(CardVariant)
            .border(0.75.dp, Border.copy(alpha = 0.7f), shape),
        contentAlignment = Alignment.Center,
    ) {
        Icon(
            painter = painterResource(agentModelIcon(id)),
            contentDescription = null,
            modifier = Modifier.size(iconSize),
            tint = agentModelIconTint(id),
        )
    }
}

@Composable
internal fun RoleBadge(icon: ImageVector, tint: Color = TextMuted, size: Dp = 32.dp) {
    val shape = RoundedCornerShape(9.dp)
    Box(
        modifier = Modifier.size(size).clip(shape).background(CardVariant)
            .border(0.75.dp, Border.copy(alpha = 0.7f), shape),
        contentAlignment = Alignment.Center,
    ) {
        Icon(icon, contentDescription = null, modifier = Modifier.size(17.dp), tint = tint)
    }
}

@Composable
internal fun Logo(id: String, size: Dp = 22.dp) {
    Icon(painterResource(agentModelIcon(id)), null, Modifier.size(size), tint = agentModelIconTint(id))
}

@Composable
internal fun GroupedCard(
    id: String,
    borderColor: Color = Border,
    containerColor: Color = Card,
    content: @Composable ColumnScope.() -> Unit,
) {
    val shape = RoundedCornerShape(CardCornerRadius)
    Column(
        modifier = Modifier.fillMaxWidth().clip(shape).background(containerColor)
            .border(1.dp, borderColor, shape).tag(id),
        content = content,
    )
}

@Composable
internal fun GroupDivider(startPadding: Dp = SpacingLg) {
    HorizontalDivider(modifier = Modifier.padding(start = startPadding), color = Border.copy(alpha = 0.85f), thickness = 1.dp)
}

@Composable
internal fun Panel(
    id: String, warning: Boolean = false, active: Boolean = false,
    onClick: (() -> Unit)? = null, content: @Composable ColumnScope.() -> Unit,
) {
    val shape = RoundedCornerShape(CardCornerRadius)
    val bg = when {
        warning -> Warning.copy(alpha = 0.08f)
        active -> Success.copy(alpha = 0.07f)
        else -> Card
    }
    val border = when {
        warning -> WarningBorder
        active -> Success.copy(alpha = 0.55f)
        else -> Border
    }
    Column(
        Modifier.fillMaxWidth().clip(shape).background(bg).border(1.dp, border, shape).tag(id)
            .then(if (onClick == null) Modifier else Modifier.clickable(onClick = onClick)).padding(SpacingLg),
        verticalArrangement = Arrangement.spacedBy(SpacingMd), content = content,
    )
}

@Composable
internal fun CalloutStrip(
    text: String,
    tone: Color = Warning,
    icon: ImageVector = if (tone == Primary || tone == TextMuted) Icons.Outlined.Info else Icons.Outlined.WarningAmber,
    actionLabel: String? = null,
    actionTag: String? = null,
    onAction: (() -> Unit)? = null,
) {
    val shape = RoundedCornerShape(10.dp)
    val bg = when (tone) {
        Warning -> Warning.copy(alpha = 0.10f)
        Danger -> Danger.copy(alpha = 0.09f)
        Primary -> Primary.copy(alpha = 0.08f)
        else -> CardVariant
    }
    val border = when (tone) {
        Warning -> Warning.copy(alpha = 0.28f)
        Danger -> Danger.copy(alpha = 0.25f)
        Primary -> Primary.copy(alpha = 0.22f)
        else -> Border
    }
    Column(
        modifier = Modifier.fillMaxWidth().clip(shape).background(bg).border(0.75.dp, border, shape)
            .padding(horizontal = SpacingMd, vertical = 10.dp),
        verticalArrangement = Arrangement.spacedBy(SpacingSm),
    ) {
        Row(
            horizontalArrangement = Arrangement.spacedBy(SpacingSm),
            verticalAlignment = Alignment.Top,
        ) {
            Icon(icon, null, tint = tone, modifier = Modifier.padding(top = 1.dp).size(16.dp))
            Text(text, style = MaterialTheme.typography.bodySmall, color = tone, modifier = Modifier.weight(1f))
        }
        if (actionLabel != null && onAction != null) {
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
                TonalButton(actionTag ?: "callout.action", actionLabel, tone = tone, click = onAction)
            }
        }
    }
}

@Composable
internal fun TonalButton(
    id: String,
    title: String,
    icon: ImageVector? = null,
    enabled: Boolean = true,
    tone: Color = Primary,
    click: () -> Unit,
) {
    val bg = if (tone == Primary) PrimaryContainer.copy(alpha = 0.65f) else tone.copy(alpha = 0.12f)
    FilledTonalButton(
        onClick = click,
        modifier = Modifier.heightIn(min = 34.dp).tag(id),
        enabled = enabled,
        shape = RoundedCornerShape(10.dp),
        colors = ButtonDefaults.filledTonalButtonColors(
            containerColor = bg,
            contentColor = tone,
            disabledContainerColor = CardVariant,
            disabledContentColor = TextSubtle,
        ),
        contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
    ) {
        if (icon != null) {
            Icon(icon, null, Modifier.size(15.dp))
            Spacer(Modifier.width(5.dp))
        }
        Text(title, style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.Medium)
    }
}

@Composable
internal fun OutlineChipButton(
    id: String,
    title: String,
    icon: ImageVector? = null,
    trailingIcon: ImageVector? = null,
    enabled: Boolean = true,
    tone: Color = TextPrimary,
    borderColor: Color = Border,
    click: () -> Unit,
) {
    OutlinedButton(
        onClick = click,
        modifier = Modifier.heightIn(min = 34.dp).tag(id),
        enabled = enabled,
        shape = RoundedCornerShape(10.dp),
        border = BorderStroke(1.dp, if (enabled) borderColor else Border.copy(alpha = 0.5f)),
        colors = ButtonDefaults.outlinedButtonColors(
            contentColor = tone,
            disabledContentColor = TextSubtle,
        ),
        contentPadding = PaddingValues(horizontal = 12.dp, vertical = 6.dp),
    ) {
        if (icon != null) {
            Icon(icon, null, Modifier.size(15.dp))
            Spacer(Modifier.width(5.dp))
        }
        Text(title, style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.Medium)
        if (trailingIcon != null) {
            Spacer(Modifier.width(3.dp))
            Icon(trailingIcon, null, Modifier.size(16.dp))
        }
    }
}

@Composable
internal fun Action(id: String, title: String, enabled: Boolean = true, color: Color = Primary, click: () -> Unit) {
    TextButton(
        onClick = click,
        modifier = Modifier.heightIn(min = 36.dp).tag(id),
        enabled = enabled,
        contentPadding = PaddingValues(horizontal = 10.dp, vertical = 4.dp),
        colors = ButtonDefaults.textButtonColors(contentColor = color),
    ) { Text(title, style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.Medium) }
}

@Composable
internal fun GroupRow(
    id: String,
    title: String,
    subtitle: String = "",
    logo: String? = null,
    enabled: Boolean = true,
    badge: String = "",
    badgeColor: Color = TextMuted,
    badgeDot: Boolean = false,
    trailingValue: String = "",
    trailingColor: Color = TextMuted,
    chevron: Boolean = true,
    expanded: Boolean? = null,
    singleLineSubtitle: Boolean = true,
    horizontalPadding: Dp = SpacingLg,
    bottomContent: (@Composable ColumnScope.() -> Unit)? = null,
    click: () -> Unit,
) {
    Column(
        modifier = Modifier.fillMaxWidth().tag(id).clickable(enabled = enabled, onClick = click)
            .padding(horizontal = horizontalPadding, vertical = 13.dp),
        verticalArrangement = Arrangement.spacedBy(SpacingSm),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(SpacingMd),
        ) {
            if (logo != null) BrandBadge(logo)
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(
                    text = title,
                    style = MaterialTheme.typography.bodyLarge,
                    fontWeight = FontWeight.Medium,
                    color = if (enabled) TextPrimary else TextSubtle,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                if (subtitle.isNotBlank()) {
                    Text(
                        text = subtitle,
                        style = MaterialTheme.typography.bodySmall,
                        color = TextMuted,
                        maxLines = if (singleLineSubtitle) 1 else 2,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
            if (trailingValue.isNotBlank()) {
                Text(
                    text = trailingValue,
                    style = MaterialTheme.typography.bodySmall,
                    color = trailingColor,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.widthIn(max = 156.dp),
                )
            }
            if (badge.isNotBlank()) Badge(badge, badgeColor, showDot = badgeDot)
            when {
                expanded != null -> Icon(
                    if (expanded) Icons.Default.ExpandLess else Icons.Default.ExpandMore,
                    contentDescription = null,
                    tint = TextSubtle,
                    modifier = Modifier.size(20.dp),
                )
                chevron && enabled -> Icon(
                    Icons.AutoMirrored.Filled.KeyboardArrowRight,
                    contentDescription = null,
                    tint = TextSubtle,
                    modifier = Modifier.size(20.dp),
                )
            }
        }
        if (bottomContent != null) {
            Column(
                modifier = Modifier.padding(start = if (logo != null) 48.dp else 0.dp),
                verticalArrangement = Arrangement.spacedBy(4.dp),
                content = bottomContent,
            )
        }
    }
}

@Composable
internal fun KeyValueRow(
    id: String,
    label: String,
    value: String,
    valueColor: Color = TextMuted,
    enabled: Boolean = true,
    click: () -> Unit,
) {
    Row(
        modifier = Modifier.fillMaxWidth().tag(id).clickable(enabled = enabled, onClick = click)
            .heightIn(min = 46.dp).padding(horizontal = SpacingLg, vertical = 11.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(SpacingMd),
    ) {
        Text(
            text = label,
            style = MaterialTheme.typography.bodyMedium,
            fontWeight = FontWeight.Medium,
            color = TextPrimary,
        )
        Text(
            text = value,
            style = MaterialTheme.typography.bodySmall,
            color = valueColor,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f),
            textAlign = androidx.compose.ui.text.style.TextAlign.End,
        )
        Icon(
            Icons.AutoMirrored.Filled.KeyboardArrowRight,
            contentDescription = null,
            tint = TextSubtle,
            modifier = Modifier.size(18.dp),
        )
    }
}

@Composable
internal fun SelectableRow(
    id: String,
    title: String,
    subtitle: String = "",
    logo: String? = null,
    enabled: Boolean = true,
    selected: Boolean = false,
    trailing: (@Composable () -> Unit)? = null,
    click: () -> Unit,
) {
    val shape = RoundedCornerShape(12.dp)
    Row(
        modifier = Modifier.fillMaxWidth().clip(shape)
            .background(if (selected) PrimaryContainer.copy(alpha = 0.6f) else Color.Transparent)
            .tag(id).clickable(enabled = enabled, onClick = click)
            .heightIn(min = 50.dp).padding(horizontal = SpacingMd, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(SpacingMd),
    ) {
        if (logo != null) BrandBadge(logo, size = 34.dp, iconSize = 18.dp)
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(
                text = title,
                style = MaterialTheme.typography.bodyLarge,
                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                color = when {
                    selected -> Primary
                    enabled -> TextPrimary
                    else -> TextSubtle
                },
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (subtitle.isNotBlank()) {
                Text(
                    text = subtitle,
                    style = MaterialTheme.typography.bodySmall,
                    color = if (selected) Primary.copy(alpha = 0.8f) else TextSubtle,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        if (trailing != null) trailing()
        if (selected) {
            Icon(Icons.Default.Check, "已选", tint = Primary, modifier = Modifier.size(20.dp))
        }
    }
}

@Composable
internal fun TukaSwitch(
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
) {
    val isDark = LocalStockColors.current.isDark
    val targetTrack = when {
        checked && isDark -> Color(0xFF4C8DF6)
        checked -> Primary
        isDark -> Color(0xFF3A4354)
        else -> Color(0xFFCBD4E1)
    }
    val thumbColor = when {
        checked -> Color.White
        isDark -> Color(0xFFE2E8F2)
        else -> Color.White
    }
    val trackColor by animateColorAsState(targetTrack, tween(160), label = "switchTrack")
    val thumbOffset by animateDpAsState(if (checked) 20.dp else 0.dp, tween(160), label = "switchThumb")
    val interaction = remember { MutableInteractionSource() }

    Box(
        modifier = modifier
            .alpha(if (enabled) 1f else 0.45f)
            .minimumInteractiveComponentSize()
            .toggleable(
                value = checked,
                enabled = enabled,
                role = Role.Switch,
                interactionSource = interaction,
                indication = null,
                onValueChange = onCheckedChange,
            ),
        contentAlignment = Alignment.Center,
    ) {
        Box(
            modifier = Modifier
                .size(width = 48.dp, height = 28.dp)
                .clip(CircleShape)
                .background(trackColor)
                .padding(3.dp),
            contentAlignment = Alignment.CenterStart,
        ) {
            Box(
                modifier = Modifier
                    .offset(x = thumbOffset)
                    .size(22.dp)
                    .shadow(if (isDark) 1.dp else 2.dp, CircleShape, clip = false)
                    .clip(CircleShape)
                    .background(thumbColor),
            )
        }
    }
}

@Composable
internal fun Toggle(
    id: String,
    title: String,
    checked: Boolean,
    enabled: Boolean = true,
    subtitle: String = "",
    modifier: Modifier = Modifier,
    change: (Boolean) -> Unit,
) {
    Row(
        modifier = modifier.fillMaxWidth().heightIn(min = 48.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(SpacingMd),
    ) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(title, style = MaterialTheme.typography.bodyLarge, fontWeight = FontWeight.Medium, color = TextPrimary)
            if (subtitle.isNotBlank()) Hint(subtitle)
        }
        TukaSwitch(
            checked = checked,
            onCheckedChange = change,
            modifier = Modifier.tag(id),
            enabled = enabled,
        )
    }
}

@Composable
internal fun Field(
    id: String,
    label: String,
    value: String,
    hint: String = "",
    number: Boolean = false,
    secret: Boolean = false,
    readonly: Boolean = false,
    error: String? = null,
    leadingIcon: ImageVector? = null,
    suffix: String? = null,
    clearable: Boolean = false,
    change: (String) -> Unit,
) {
    var visible by remember { mutableStateOf(false) }
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        OutlinedTextField(
            value = value,
            onValueChange = change,
            modifier = Modifier.fillMaxWidth().tag(id),
            label = { Text(label) },
            singleLine = true,
            readOnly = readonly,
            placeholder = if (hint.isNotBlank()) ({ Text(hint, color = TextSubtle, maxLines = 1, overflow = TextOverflow.Ellipsis) }) else null,
            isError = error != null,
            shape = RoundedCornerShape(12.dp),
            colors = OutlinedTextFieldDefaults.colors(
                focusedBorderColor = Primary,
                unfocusedBorderColor = Border,
                focusedLabelColor = Primary,
                unfocusedLabelColor = TextMuted,
                cursorColor = Primary,
                focusedTextColor = TextPrimary,
                unfocusedTextColor = TextPrimary,
            ),
            textStyle = if (readonly) MaterialTheme.typography.bodyMedium.copy(fontFamily = FontFamily.Monospace)
                else MaterialTheme.typography.bodyMedium,
            keyboardOptions = KeyboardOptions(
                keyboardType = when {
                    number -> KeyboardType.Number
                    secret -> KeyboardType.Password
                    else -> KeyboardType.Text
                },
            ),
            visualTransformation = if (secret && !visible) PasswordVisualTransformation() else VisualTransformation.None,
            leadingIcon = leadingIcon?.let { icon ->
                { Icon(icon, null, tint = TextSubtle, modifier = Modifier.size(20.dp)) }
            },
            suffix = suffix?.let { text -> { Text(text, style = MaterialTheme.typography.bodySmall, color = TextSubtle) } },
            trailingIcon = when {
                secret -> ({
                    IconButton({ visible = !visible }, Modifier.tag("$id.visibility")) {
                        Icon(
                            if (visible) Icons.Default.VisibilityOff else Icons.Default.Visibility,
                            if (visible) "隐藏密钥" else "显示密钥",
                            tint = TextMuted,
                        )
                    }
                })
                clearable && value.isNotEmpty() -> ({
                    IconButton({ change("") }) {
                        Icon(Icons.Default.Close, "清空", tint = TextSubtle, modifier = Modifier.size(18.dp))
                    }
                })
                else -> null
            },
        )
        if (error != null) Hint(error, Danger, Modifier.padding(start = SpacingXs))
    }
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
        dismissButton = { Action("$id.cancel", "取消", color = TextMuted, click = dismiss) },
    )
}

@Composable
internal fun Sheet(
    id: String,
    title: String,
    close: () -> Unit,
    subtitle: String = "",
    full: Boolean = false,
    content: @Composable ColumnScope.() -> Unit,
) {
    val sheet = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    var height by remember { mutableIntStateOf(0) }
    SyncExpandedBottomSheetOnHeightChange(sheet, height, close)
    ModalBottomSheet(
        onDismissRequest = close,
        sheetState = sheet,
        containerColor = Card,
        contentWindowInsets = { WindowInsets.statusBars },
        modifier = Modifier.tagRoot(id),
    ) {
        Column(
            Modifier.fillMaxWidth()
                .then(if (full) Modifier.fillMaxHeight() else Modifier.verticalScroll(rememberScrollState()))
                .onSizeChanged { height = it.height }
                .imePadding()
                .navigationBarsPadding()
                .padding(horizontal = SpacingLg)
                .padding(bottom = SpacingXl),
            verticalArrangement = Arrangement.spacedBy(SpacingSm),
        ) {
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(title, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold, color = TextPrimary)
                if (subtitle.isNotBlank()) Hint(subtitle, TextSubtle)
            }
            Spacer(Modifier.height(2.dp))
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
            Column(
                Modifier.fillMaxSize().verticalScroll(rememberScrollState())
                    .padding(horizontal = PageHorizontalPadding)
                    .padding(top = SpacingMd, bottom = SpacingXl),
                verticalArrangement = Arrangement.spacedBy(SpacingLg),
            ) {
                if (state.notice != null) NoticeBanner(state.notice, BannerTone.Info, Modifier.tag("notice"))
                content()
            }
            if (hub) PullRefreshIndicator(state.loading, pull, Modifier.align(Alignment.TopCenter))
        }
        if (preview != null) {
            Row(
                modifier = Modifier.fillMaxWidth().background(WarningBg)
                    .padding(horizontal = SpacingLg, vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(SpacingSm),
            ) {
                Icon(Icons.Outlined.WarningAmber, null, tint = Warning, modifier = Modifier.size(16.dp))
                Text(preview, style = MaterialTheme.typography.bodySmall, color = Warning, modifier = Modifier.weight(1f))
            }
        }
        if (dirty) {
            Surface(color = Card, shadowElevation = 6.dp) {
                Column(Modifier.fillMaxWidth()) {
                    HorizontalDivider(color = Border)
                    Row(
                        Modifier.fillMaxWidth().padding(horizontal = SpacingLg, vertical = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(SpacingSm),
                    ) {
                        StatusDot(Warning, size = 7.dp)
                        Text("未保存更改", style = MaterialTheme.typography.bodySmall, fontWeight = FontWeight.Medium,
                            color = Warning, modifier = Modifier.weight(1f))
                        Action("undo", "撤销", !state.saving, color = TextMuted, click = undo)
                        Button(
                            onClick = save,
                            modifier = Modifier.height(40.dp).tag("save"),
                            enabled = !state.saving && valid,
                            shape = RoundedCornerShape(12.dp),
                            contentPadding = PaddingValues(horizontal = 18.dp),
                        ) { Text("保存并生效", style = MaterialTheme.typography.labelLarge) }
                    }
                }
            }
        }
    }
    if (state.saving) {
        androidx.compose.ui.window.Dialog(
            onDismissRequest = {},
            properties = androidx.compose.ui.window.DialogProperties(dismissOnBackPress = false, dismissOnClickOutside = false),
        ) {
            Surface(Modifier.tagRoot("saving"), shape = RoundedCornerShape(16.dp), color = Card) {
                Row(
                    Modifier.padding(horizontal = 24.dp, vertical = 18.dp),
                    horizontalArrangement = Arrangement.spacedBy(SpacingMd),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    LoadingSpinner(Modifier.size(20.dp), strokeWidth = 2.5.dp)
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
