package com.anonymous.stocknative.nativeapp.ui

import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.withInfiniteAnimationFrameNanos
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.progressSemantics
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.ErrorOutline
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ProgressIndicatorDefaults
import androidx.compose.material3.SheetState
import androidx.compose.material3.SheetValue
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.LongState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp

enum class BannerTone {
    Info,
    Success,
    Error,
}

@Composable
fun PageTopBar(
    title: String,
    onBack: () -> Unit,
    modifier: Modifier = Modifier,
    backTestTag: String? = null,
    actions: @Composable RowScope.() -> Unit = {},
) {
    Column(
        modifier = modifier
            .fillMaxWidth()
            .background(Background),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .height(52.dp)
                .padding(horizontal = SpacingXs),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            IconButton(
                onClick = onBack,
                modifier = if (backTestTag != null) Modifier.testTag(backTestTag) else Modifier,
            ) {
                Icon(
                    imageVector = Icons.AutoMirrored.Filled.ArrowBack,
                    contentDescription = "返回",
                    tint = TextPrimary,
                )
            }
            Text(
                text = title,
                style = MaterialTheme.typography.titleMedium,
                fontWeight = FontWeight.SemiBold,
                color = TextPrimary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier
                    .weight(1f)
                    .padding(horizontal = SpacingXs),
            )
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(SpacingXs),
                modifier = Modifier.padding(end = SpacingSm),
                content = actions,
            )
        }
        HorizontalDivider(color = Border.copy(alpha = 0.7f))
    }
}

@Composable
fun NoticeBanner(
    text: String,
    tone: BannerTone,
    modifier: Modifier = Modifier,
) {
    val borderColor = when (tone) {
        BannerTone.Info -> Primary.copy(alpha = 0.35f)
        BannerTone.Success -> Success.copy(alpha = 0.35f)
        BannerTone.Error -> DangerBorder
    }
    val backgroundColor = when (tone) {
        BannerTone.Info -> PrimaryContainer.copy(alpha = 0.65f)
        BannerTone.Success -> SuccessBg
        BannerTone.Error -> DangerBg
    }
    val textColor = when (tone) {
        BannerTone.Info -> Primary
        BannerTone.Success -> Success
        BannerTone.Error -> Danger
    }

    Box(
        modifier = modifier
            .fillMaxWidth()
            .border(1.dp, borderColor, RoundedCornerShape(12.dp))
            .background(backgroundColor, RoundedCornerShape(12.dp))
            .padding(horizontal = SpacingMd, vertical = 10.dp),
    ) {
        Text(
            text = text,
            style = MaterialTheme.typography.bodySmall,
            color = textColor,
        )
    }
}

internal data class SpinnerArc(
    val startAngle: Float,
    val sweepAngle: Float,
)

private const val SPINNER_ROTATION_DURATION_MS = 1332L
private const val SPINNER_ROTATIONS_PER_CYCLE = 5
private const val SPINNER_START_ANGLE_OFFSET = -90f
private const val SPINNER_BASE_ROTATION_ANGLE = 286f
private const val SPINNER_JUMP_ROTATION_ANGLE = 290f
private const val SPINNER_ROTATION_ANGLE_OFFSET =
    (SPINNER_BASE_ROTATION_ANGLE + SPINNER_JUMP_ROTATION_ANGLE) % 360f
private const val SPINNER_MIN_SWEEP_ANGLE = 24f
private const val SPINNER_MAX_EXTRA_SWEEP_ANGLE = 270f
private val SpinnerCircularEasing = CubicBezierEasing(0.4f, 0f, 0.2f, 1f)

internal fun computeSpinnerArc(elapsedMillis: Long): SpinnerArc {
    val safeElapsed = elapsedMillis.coerceAtLeast(0L)
    val rotationIndex = ((safeElapsed / SPINNER_ROTATION_DURATION_MS) % SPINNER_ROTATIONS_PER_CYCLE).toInt()
    val phase = (safeElapsed % SPINNER_ROTATION_DURATION_MS).toFloat() / SPINNER_ROTATION_DURATION_MS.toFloat()
    val baseRotation = phase * SPINNER_BASE_ROTATION_ANGLE
    val headAngle = if (phase < 0.5f) {
        SpinnerCircularEasing.transform(phase * 2f) * SPINNER_JUMP_ROTATION_ANGLE
    } else {
        SPINNER_JUMP_ROTATION_ANGLE
    }
    val tailAngle = if (phase < 0.5f) {
        0f
    } else {
        SpinnerCircularEasing.transform((phase - 0.5f) * 2f) * SPINNER_JUMP_ROTATION_ANGLE
    }
    val rawSweep = (headAngle - tailAngle).coerceAtLeast(0f)
    val sweep = SPINNER_MIN_SWEEP_ANGLE +
        rawSweep * (SPINNER_MAX_EXTRA_SWEEP_ANGLE / SPINNER_JUMP_ROTATION_ANGLE)
    val rotationOffset = (rotationIndex * SPINNER_ROTATION_ANGLE_OFFSET) % 360f
    val startAngle = SPINNER_START_ANGLE_OFFSET + rotationOffset + baseRotation + tailAngle
    return SpinnerArc(startAngle = startAngle, sweepAngle = sweep)
}

internal fun computePulseAlpha(
    elapsedMillis: Long,
    durationMillis: Int,
    delayMillis: Int = 0,
    minAlpha: Float = 0.25f,
    maxAlpha: Float = 1f,
): Float {
    if (durationMillis <= 0) return maxAlpha
    val shifted = elapsedMillis - delayMillis.toLong()
    if (shifted <= 0L) return minAlpha
    val halfCycle = durationMillis.toLong()
    val fullCycle = halfCycle * 2L
    val inCycle = shifted % fullCycle
    val fraction = if (inCycle <= halfCycle) {
        inCycle.toFloat() / halfCycle.toFloat()
    } else {
        (fullCycle - inCycle).toFloat() / halfCycle.toFloat()
    }
    return minAlpha + (maxAlpha - minAlpha) * fraction
}

/**
 * 基于 [withInfiniteAnimationFrameNanos] 的连续计时器（毫秒）。
 *
 * Material 3 的 `CircularProgressIndicator` 与 `rememberInfiniteTransition` 会响应系统
 * `animator_duration_scale`：当设备在开发者选项、省电模式或无障碍设置中关闭系统动画（缩放为 0）时，
 * `InfiniteTransition` 会直接执行 `skipToEnd()` 并挂起，导致转圈指示器退化为静止圆点。
 * 使用帧回调直接驱动后，即使系统动画被关闭，进行中的状态仍能顺滑旋转，且应用退后台时会随帧时钟自动暂停。
 */
@Composable
fun rememberContinuousElapsedMillis(active: Boolean = true): LongState {
    val elapsedMillis = remember { mutableLongStateOf(0L) }
    LaunchedEffect(active) {
        if (!active) return@LaunchedEffect
        val baseElapsed = elapsedMillis.longValue
        val startNanos = withInfiniteAnimationFrameNanos { it }
        while (true) {
            withInfiniteAnimationFrameNanos { frameNanos ->
                elapsedMillis.longValue =
                    baseElapsed + ((frameNanos - startNanos) / 1_000_000L).coerceAtLeast(0L)
            }
        }
    }
    return elapsedMillis
}

@Composable
fun LoadingSpinner(
    modifier: Modifier = Modifier,
    color: Color = MaterialTheme.colorScheme.primary,
    strokeWidth: Dp = ProgressIndicatorDefaults.CircularStrokeWidth,
    trackColor: Color = Color.Transparent,
    strokeCap: StrokeCap = StrokeCap.Round,
    animating: Boolean = true,
) {
    val elapsedMillis = rememberContinuousElapsedMillis(active = animating)
    val stroke = with(LocalDensity.current) {
        Stroke(width = strokeWidth.toPx(), cap = strokeCap)
    }
    Canvas(
        modifier = modifier
            .progressSemantics()
            .size(40.dp),
    ) {
        val diameter = size.minDimension
        if (diameter <= 0f) return@Canvas
        val strokePx = stroke.width.coerceAtMost(diameter / 2f)
        val arcSize = Size(diameter - strokePx, diameter - strokePx)
        val topLeft = Offset(
            x = (size.width - arcSize.width) / 2f,
            y = (size.height - arcSize.height) / 2f,
        )
        if (trackColor != Color.Transparent) {
            drawArc(
                color = trackColor,
                startAngle = 0f,
                sweepAngle = 360f,
                useCenter = false,
                topLeft = topLeft,
                size = arcSize,
                style = stroke,
            )
        }
        val arc = computeSpinnerArc(elapsedMillis.longValue)
        drawArc(
            color = color,
            startAngle = arc.startAngle,
            sweepAngle = arc.sweepAngle,
            useCenter = false,
            topLeft = topLeft,
            size = arcSize,
            style = stroke,
        )
    }
}

@Composable
fun LoadingState(
    text: String,
    animating: Boolean = true,
) {
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .padding(vertical = 28.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(SpacingSm),
    ) {
        LoadingSpinner(animating = animating)
        Text(text = text, color = TextMuted)
    }
}

@Composable
fun SectionCard(
    modifier: Modifier = Modifier,
    contentPadding: Dp = SpacingLg,
    content: @Composable () -> Unit,
) {
    Box(
        modifier = modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(CardCornerRadius))
            .background(Card, RoundedCornerShape(CardCornerRadius))
            .border(1.dp, Border, RoundedCornerShape(CardCornerRadius))
            .padding(contentPadding),
    ) {
        content()
    }
}

@Composable
fun LabelValueRow(
    label: String,
    value: String,
    valueColor: Color = TextPrimary,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(vertical = SpacingXs),
        horizontalArrangement = Arrangement.spacedBy(SpacingMd),
        verticalAlignment = Alignment.Top,
    ) {
        Text(label, color = TextMuted, style = MaterialTheme.typography.bodySmall)
        Text(
            text = value,
            color = valueColor,
            style = MaterialTheme.typography.bodySmall,
            modifier = Modifier.weight(1f),
            textAlign = TextAlign.End,
        )
    }
}


@Composable
fun EmptyState(
    icon: ImageVector,
    message: String,
    modifier: Modifier = Modifier,
) {
    Column(
        modifier = modifier
            .fillMaxWidth()
            .padding(vertical = SpacingXl),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(SpacingSm),
    ) {
        Icon(
            imageVector = icon,
            contentDescription = null,
            tint = TextSubtle,
            modifier = Modifier.size(40.dp),
        )
        Text(
            text = message,
            color = TextMuted,
            style = MaterialTheme.typography.bodySmall,
            textAlign = TextAlign.Center,
        )
    }
}

@Composable
fun ErrorState(
    message: String,
    onRetry: (() -> Unit)? = null,
    modifier: Modifier = Modifier,
) {
    Column(
        modifier = modifier
            .fillMaxSize()
            .padding(PageHorizontalPadding),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(SpacingMd, Alignment.CenterVertically),
    ) {
        Icon(
            imageVector = Icons.Filled.ErrorOutline,
            contentDescription = null,
            tint = Danger,
            modifier = Modifier.size(40.dp),
        )
        Text(
            text = message,
            color = TextMuted,
            style = MaterialTheme.typography.bodySmall,
            textAlign = TextAlign.Center,
        )
        if (onRetry != null) {
            Button(onClick = onRetry) {
                Text("重试")
            }
        }
    }
}

@Composable
fun RequireAuth(
    isLoggedIn: Boolean,
    isRestoring: Boolean,
    loginContent: @Composable () -> Unit,
    content: @Composable () -> Unit,
) {
    when {
        isRestoring -> {
            Column(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(PageHorizontalPadding),
                verticalArrangement = Arrangement.Center,
            ) {
                LoadingState("正在恢复登录状态...")
            }
        }
        !isLoggedIn -> {
            BoxWithConstraints(
                modifier = Modifier
                    .fillMaxSize()
                    .imePadding(),
            ) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .heightIn(min = maxHeight)
                        .verticalScroll(rememberScrollState())
                        .padding(horizontal = PageHorizontalPadding, vertical = SpacingLg),
                    verticalArrangement = Arrangement.Center,
                ) {
                    loginContent()
                }
            }
        }
        else -> content()
    }
}

/**
 * 修复 Material 3 ModalBottomSheet 在打开动画期间内容异步撑高（如详情正文加载完成、
 * MarkdownTextView 重测或表单展开）导致停留在旧高度、进而拖动操作手柄直接误关，
 * 以及在关闭系统动画或高度突变时滑入 Hidden 但未触发 onDismissRequest 留下全屏透明
 * 僵尸窗口吞掉触摸事件的问题。
 * 在高度变化后的下一帧（确保新锚点已写入）重新对齐到 Expanded 锚点，并在已展示后
 * 意外落回 Hidden 时兜底触发 [onUnexpectedHidden]。
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SyncExpandedBottomSheetOnHeightChange(
    sheetState: SheetState,
    contentHeightPx: Int,
    onUnexpectedHidden: (() -> Unit)? = null,
) {
    var previousHeightPx by remember(sheetState) { mutableIntStateOf(0) }
    val latestOnUnexpectedHidden by rememberUpdatedState(onUnexpectedHidden)
    LaunchedEffect(sheetState, contentHeightPx) {
        val prev = previousHeightPx
        previousHeightPx = contentHeightPx
        if (prev > 0 && contentHeightPx > 0 && contentHeightPx != prev && sheetState.targetValue != SheetValue.Hidden) {
            withFrameNanos { }
            if (sheetState.targetValue != SheetValue.Hidden) {
                runCatching { sheetState.expand() }
            }
        }
    }
    LaunchedEffect(sheetState) {
        if (latestOnUnexpectedHidden == null) return@LaunchedEffect
        var hasBeenVisible = false
        snapshotFlow { sheetState.currentValue to sheetState.targetValue }.collect { (current, target) ->
            if (current != SheetValue.Hidden || target != SheetValue.Hidden) {
                hasBeenVisible = true
            } else if (hasBeenVisible) {
                withFrameNanos { }
                if (sheetState.currentValue == SheetValue.Hidden && sheetState.targetValue == SheetValue.Hidden) {
                    latestOnUnexpectedHidden?.invoke()
                }
            }
        }
    }
}
