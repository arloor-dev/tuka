@file:OptIn(ExperimentalComposeUiApi::class)

package com.anonymous.stocknative.nativeapp.feature.agent

import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.automirrored.filled.OpenInNew
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Computer
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.ErrorOutline
import androidx.compose.material.icons.filled.Image
import androidx.compose.material.icons.filled.Language
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import kotlin.math.roundToInt
import com.anonymous.stocknative.nativeapp.core.agent.AgentEvent
import com.anonymous.stocknative.nativeapp.core.agent.TukaTarget
import com.anonymous.stocknative.nativeapp.ui.Background
import com.anonymous.stocknative.nativeapp.ui.Border
import com.anonymous.stocknative.nativeapp.ui.Card
import com.anonymous.stocknative.nativeapp.ui.CardVariant
import com.anonymous.stocknative.nativeapp.ui.Danger
import com.anonymous.stocknative.nativeapp.ui.Primary
import com.anonymous.stocknative.nativeapp.ui.PrimaryContainer
import com.anonymous.stocknative.nativeapp.ui.SpacingMd
import com.anonymous.stocknative.nativeapp.ui.SpacingSm
import com.anonymous.stocknative.nativeapp.ui.SpacingXs
import com.anonymous.stocknative.nativeapp.ui.Success
import com.anonymous.stocknative.nativeapp.ui.TextMuted
import com.anonymous.stocknative.nativeapp.ui.TextPrimary
import com.anonymous.stocknative.nativeapp.ui.TextSubtle
import io.noties.markwon.Markwon
import kotlinx.coroutines.delay
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.longOrNull
import java.net.URI

private val WarningColor = Color(0xFFD97706)

internal fun isSubagentToolName(name: String?): Boolean =
    name == "browser_agent" || name == "computer_agent"

data class SubagentStep(
    val step: Int,
    val action: String,
    val screenshotPath: String? = null,
)

data class SubagentProgressKey(
    val sessionId: String,
    val invocationId: String,
    val callId: String,
)

internal data class SelectedSubagentRef(
    val invocationId: String?,
    val callId: String?,
    val callLocation: ToolPartLocation?,
    val resultLocation: ToolPartLocation?,
    val fallbackExecution: ToolExecution,
)

internal fun isSubagentScreenshotStep(action: String): Boolean {
    val trimmed = action.trim()
    return trimmed.equals("screenshot", ignoreCase = true) ||
        trimmed.equals("capture", ignoreCase = true)
}

internal fun recordSubagentProgressStep(
    existing: Map<Int, SubagentStep>,
    step: Int,
    action: String,
    screenshotPath: String? = null,
): Map<Int, SubagentStep> {
    if (step <= 0 || action.isBlank()) return existing
    val next = existing.toMutableMap()
    val prev = next[step]
    val cleanedShot = screenshotPath?.trim()?.takeIf { it.isNotEmpty() }
    if (prev != null) {
        // crop_screenshot reuses the current step number; never overwrite a screenshot/snapshot step.
        if (action.equals("crop_screenshot", ignoreCase = true) &&
            !prev.action.equals("crop_screenshot", ignoreCase = true)
        ) {
            return existing
        }
        next[step] = prev.copy(
            action = action,
            screenshotPath = cleanedShot ?: prev.screenshotPath,
        )
    } else {
        next[step] = SubagentStep(
            step = step,
            action = action,
            screenshotPath = cleanedShot,
        )
    }
    return next
}

internal fun resolveSubagentSteps(
    live: Map<Int, SubagentStep>?,
    result: JsonElement?,
): List<SubagentStep> {
    val merged = sortedMapOf<Int, SubagentStep>()
    val resObj = result as? JsonObject

    val stepRecords = resObj?.get("step_records") as? JsonArray
    stepRecords?.forEach { elem ->
        val obj = elem as? JsonObject ?: return@forEach
        val stepNum = obj.intField("step") ?: return@forEach
        val action = obj.stringField("action")
        if (stepNum > 0 && action.isNotEmpty()) {
            val shot = obj.stringField("screenshot_path").ifEmpty {
                obj.stringField("screenshotPath")
            }.takeIf { it.isNotEmpty() }
            val updated = recordSubagentProgressStep(merged, stepNum, action, shot)
            merged.clear()
            merged.putAll(updated)
        }
    }

    val details = resObj?.get("screenshot_details") as? JsonArray
    details?.forEach { elem ->
        val obj = elem as? JsonObject ?: return@forEach
        val kind = obj.stringField("kind")
        if (kind.equals("crop", ignoreCase = true)) return@forEach
        val stepNum = obj.intField("step") ?: return@forEach
        val path = obj.stringField("path")
        if (stepNum > 0 && path.isNotEmpty()) {
            val prev = merged[stepNum]
            if (prev != null) {
                if (prev.screenshotPath.isNullOrBlank()) {
                    merged[stepNum] = prev.copy(screenshotPath = path)
                }
            } else {
                merged[stepNum] = SubagentStep(
                    step = stepNum,
                    action = "screenshot",
                    screenshotPath = path,
                )
            }
        }
    }

    live?.forEach { (stepNum, entry) ->
        val prev = merged[stepNum]
        if (prev != null) {
            if (prev.screenshotPath.isNullOrBlank() && !entry.screenshotPath.isNullOrBlank()) {
                merged[stepNum] = prev.copy(screenshotPath = entry.screenshotPath)
            }
        } else {
            merged[stepNum] = entry
        }
    }

    return merged.values.toList()
}

internal fun extractSubagentScreenshots(result: JsonElement?): List<String> {
    val resObj = result as? JsonObject ?: return emptyList()
    val shots = resObj["screenshots"] as? JsonArray ?: return emptyList()
    return shots.mapNotNull { elem ->
        (elem as? JsonPrimitive)?.contentOrNull?.trim()?.takeIf { it.isNotEmpty() }
    }
}

internal fun normalizeScreenshotPathKey(raw: String): String {
    val trimmed = raw.trim()
    val withoutFile = when {
        trimmed.startsWith("file:///", ignoreCase = true) -> trimmed.removePrefix("file:///")
        trimmed.startsWith("file://", ignoreCase = true) -> trimmed.removePrefix("file://")
        else -> trimmed
    }
    return withoutFile.replace('\\', '/').lowercase()
}

internal fun isSubagentScreenshotPath(raw: String): Boolean {
    val trimmed = raw.trim()
    if (trimmed.isEmpty()) return false
    val normalized = when {
        trimmed.startsWith("file:///", ignoreCase = true) -> trimmed.removePrefix("file:///")
        trimmed.startsWith("file://", ignoreCase = true) -> trimmed.removePrefix("file://")
        else -> trimmed
    }.replace('\\', '/')
    val parts = normalized.split('/').filter { it.isNotEmpty() }
    if (parts.size < 5) return false
    val file = parts[parts.size - 1].lowercase()
    val screenshotsDir = parts[parts.size - 2]
    val runDir = parts[parts.size - 5]
    val validExt = file.endsWith(".png") ||
        file.endsWith(".jpg") ||
        file.endsWith(".jpeg") ||
        file.endsWith(".webp") ||
        file.endsWith(".gif")
    val validPrefix = file.startsWith("shot-") || file.startsWith("crop-")
    val validRunDir = runDir.equals("browser-runs", ignoreCase = true) ||
        runDir.equals("computer-runs", ignoreCase = true)
    return validExt && validPrefix && screenshotsDir.equals("screenshots", ignoreCase = true) && validRunDir
}

private val SUBAGENT_SCREENSHOT_PATH_REGEX = Regex(
    """(?:file:///|[A-Za-z]:[\\/]|(?<![A-Za-z0-9_:/\\])/)[^\s`"'()<>:：，。；！？（）【】]+?[\\/](?:browser-runs|computer-runs)[\\/][^\\/\s`"'()<>:：，。；！？（）【】]+[\\/][^\\/\s`"'()<>:：，。；！？（）【】]+[\\/]screenshots[\\/](?:shot|crop)-[^\\/\s`"'()<>:：，。；！？（）【】]+\.(?:png|jpe?g|webp|gif)""",
    RegexOption.IGNORE_CASE,
)

internal fun extractSubagentScreenshotPathsFromText(text: String): List<String> {
    if (text.isBlank()) return emptyList()
    if (!text.contains("browser-runs", ignoreCase = true) &&
        !text.contains("computer-runs", ignoreCase = true)
    ) {
        return emptyList()
    }
    val seen = linkedSetOf<String>()
    val results = mutableListOf<String>()
    SUBAGENT_SCREENSHOT_PATH_REGEX.findAll(text).forEach { match ->
        val candidate = match.value.trimEnd('.', ',', ';', ')', ']', '。', '，', '；')
        if (isSubagentScreenshotPath(candidate)) {
            val key = normalizeScreenshotPathKey(candidate)
            if (seen.add(key)) {
                results += candidate
            }
        }
    }
    return results
}

internal enum class SubagentStatus {
    RUNNING,
    COMPLETED,
    PARTIAL,
    INTERRUPTED,
    ERROR,
}

internal data class SubagentExecutionView(
    val toolName: String,
    val isComputer: Boolean,
    val title: String,
    val status: SubagentStatus,
    val statusLabel: String,
    val task: String,
    val taskPreview: String,
    val latestStepLabel: String?,
    val stepsCount: Int?,
    val browser: String,
    val profile: String,
    val mode: String,
    val tabGroup: String,
    val pageTitle: String,
    val currentUrl: String,
    val shortUrl: String,
    val platform: String,
    val targetApp: String,
    val targetTitle: String,
    val windowId: Long?,
    val summary: String?,
    val errorText: String?,
    val resolvedSteps: List<SubagentStep>,
    val remainingScreenshots: List<String>,
    val totalScreenshotCount: Int,
    val galleryImages: List<ViewerImage>,
)

internal fun buildSubagentExecutionView(
    execution: ToolExecution,
    liveSteps: Map<Int, SubagentStep>?,
    sessionRunning: Boolean,
): SubagentExecutionView {
    val toolName = execution.call?.name ?: execution.result?.name ?: "browser_agent"
    val isComputer = toolName == "computer_agent"
    val title = if (isComputer) "桌面操控子代理" else "浏览器子代理"
    val argsObj = execution.call?.args as? JsonObject
    val resObj = execution.result?.result as? JsonObject

    val completed = execution.result != null
    val done = completed || !sessionRunning
    val errorText = resObj?.get("error")?.let { elem ->
        (elem as? JsonPrimitive)?.contentOrNull ?: elem.toString()
    }?.takeIf { it.isNotBlank() }
    val stopReason = resObj?.stringField("stop_reason").orEmpty()
    val interrupted = (done && !completed) ||
        stopReason.equals("cancelled", ignoreCase = true) ||
        stopReason.equals("human_takeover", ignoreCase = true) ||
        (errorText != null && (errorText.contains("cancelled", ignoreCase = true) || errorText.contains("canceled", ignoreCase = true)))
    val isError = !interrupted && errorText != null
    val isPartial = resObj?.boolField("partial") == true

    val status = when {
        !done -> SubagentStatus.RUNNING
        interrupted -> SubagentStatus.INTERRUPTED
        isError -> SubagentStatus.ERROR
        isPartial -> SubagentStatus.PARTIAL
        else -> SubagentStatus.COMPLETED
    }
    val statusLabel = when (status) {
        SubagentStatus.RUNNING -> "运行中"
        SubagentStatus.INTERRUPTED -> "已停止"
        SubagentStatus.ERROR -> "执行失败"
        SubagentStatus.PARTIAL -> "部分完成"
        SubagentStatus.COMPLETED -> "已完成"
    }

    val task = argsObj?.stringField("task").orEmpty().trim()
    val taskPreview = task.lineSequence().firstOrNull()?.trim()?.take(120).orEmpty()

    val resolvedSteps = resolveSubagentSteps(liveSteps, execution.result?.result)
    val latestStepLabel = liveSteps?.maxByOrNull { it.key }?.let { (n, s) ->
        "第 ${n.toString().padStart(2, '0')} 步 · ${s.action}"
    }
    val stepsCount = resObj?.intField("steps")?.takeIf { it > 0 }
        ?: resolvedSteps.size.takeIf { it > 0 }

    val browser = resObj?.stringField("browser").orEmpty()
    val profile = resObj?.stringField("profile").orEmpty()
    val mode = resObj?.stringField("mode").orEmpty()
    val tabGroup = resObj?.stringField("tab_group").orEmpty()
        .ifEmpty { argsObj?.stringField("tab_group").orEmpty() }
    val pageTitle = resObj?.stringField("page_title").orEmpty()
    val currentUrl = resObj?.stringField("current_url").orEmpty()
    val shortUrl = formatShortUrl(currentUrl)

    val platform = resObj?.stringField("platform").orEmpty()
    val targetApp = resObj?.stringField("target_app").orEmpty()
        .ifEmpty { argsObj?.stringField("app").orEmpty() }
    val targetTitle = argsObj?.stringField("title").orEmpty()
    val windowId = argsObj?.longField("window_id")

    val summary = if (resObj != null && errorText == null) {
        resObj.stringField("summary").ifEmpty { formatStructured(resObj) }.takeIf { it.isNotBlank() }
    } else {
        null
    }

    val allScreenshots = extractSubagentScreenshots(execution.result?.result)
    val inlineKeys = mutableSetOf<String>()
    val gallery = mutableListOf<ViewerImage>()
    resolvedSteps.forEach { step ->
        val path = step.screenshotPath
        if (isSubagentScreenshotStep(step.action) && !path.isNullOrBlank()) {
            inlineKeys += normalizeScreenshotPathKey(path)
            gallery += ViewerImage(
                url = path,
                contentDescription = "第 ${step.step.toString().padStart(2, '0')} 步 · ${step.action}",
            )
        }
    }
    val remainingScreenshots = allScreenshots.filter { shot ->
        normalizeScreenshotPathKey(shot) !in inlineKeys
    }
    remainingScreenshots.forEachIndexed { idx, shot ->
        val fileName = shot.replace('\\', '/').substringAfterLast('/').ifBlank { "页面截图 ${idx + 1}" }
        gallery += ViewerImage(url = shot, contentDescription = fileName)
    }

    return SubagentExecutionView(
        toolName = toolName,
        isComputer = isComputer,
        title = title,
        status = status,
        statusLabel = statusLabel,
        task = task,
        taskPreview = taskPreview,
        latestStepLabel = latestStepLabel,
        stepsCount = stepsCount,
        browser = browser,
        profile = profile,
        mode = mode,
        tabGroup = tabGroup,
        pageTitle = pageTitle,
        currentUrl = currentUrl,
        shortUrl = shortUrl,
        platform = platform,
        targetApp = targetApp,
        targetTitle = targetTitle,
        windowId = windowId,
        summary = summary,
        errorText = errorText,
        resolvedSteps = resolvedSteps,
        remainingScreenshots = remainingScreenshots,
        totalScreenshotCount = gallery.size,
        galleryImages = gallery,
    )
}

internal fun resolveSelectedSubagentExecution(
    ref: SelectedSubagentRef,
    events: List<AgentEvent>,
    toolExecutions: ToolExecutionIndex,
): ToolExecution {
    ref.callLocation?.let { loc ->
        toolExecutions.byCallLocation[loc]?.let { return it }
    }
    ref.resultLocation?.let { loc ->
        toolExecutions.unmatchedResults[loc]?.let { return it }
    }
    if (!ref.callId.isNullOrBlank()) {
        val byCallId = toolExecutions.byCallLocation.values.firstOrNull { exec ->
            exec.call?.callId == ref.callId &&
                (ref.invocationId.isNullOrBlank() || exec.invocationId == ref.invocationId)
        }
        if (byCallId != null) return byCallId
    }
    return ref.fallbackExecution
}

private fun JsonObject.stringField(key: String): String =
    (this[key] as? JsonPrimitive)?.contentOrNull?.trim().orEmpty()

private fun JsonObject.intField(key: String): Int? =
    (this[key] as? JsonPrimitive)?.intOrNull

private fun JsonObject.longField(key: String): Long? =
    (this[key] as? JsonPrimitive)?.longOrNull

private fun JsonObject.boolField(key: String): Boolean? =
    (this[key] as? JsonPrimitive)?.booleanOrNull

private fun formatShortUrl(rawUrl: String): String {
    val trimmed = rawUrl.trim()
    if (trimmed.isEmpty()) return ""
    return runCatching {
        val uri = URI(trimmed)
        val host = uri.host?.takeIf { it.isNotBlank() } ?: return trimmed
        val path = uri.rawPath.orEmpty().trimEnd('/')
        val combined = if (path.isNotEmpty()) "$host$path" else host
        if (combined.length > 56) combined.take(55) + "…" else combined
    }.getOrDefault(trimmed.take(56))
}

private fun browserDisplayName(raw: String): String = when (raw.lowercase()) {
    "edge" -> "Microsoft Edge"
    "chrome" -> "Google Chrome"
    else -> raw
}

private fun browserModeDisplayName(raw: String): String = when (raw) {
    "extension_bridge", "extension", "attached" -> "扩展接管"
    "direct_cdp" -> "直连 CDP"
    "launched", "staged" -> "独立会话"
    else -> raw
}

private fun platformDisplayName(raw: String): String = when (raw.lowercase()) {
    "windows" -> "Windows"
    "darwin", "macos" -> "macOS"
    else -> raw
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun SubagentCallCard(
    execution: ToolExecution,
    liveSteps: Map<Int, SubagentStep>?,
    sessionRunning: Boolean,
    selected: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val view = remember(execution, liveSteps, sessionRunning) {
        buildSubagentExecutionView(execution, liveSteps, sessionRunning)
    }
    val shape = RoundedCornerShape(14.dp)
    val borderColor = if (selected) Primary.copy(alpha = 0.65f) else Border
    val iconTint = when (view.status) {
        SubagentStatus.ERROR -> Danger
        SubagentStatus.INTERRUPTED, SubagentStatus.PARTIAL -> WarningColor
        else -> Primary
    }
    val iconBg = iconTint.copy(alpha = 0.12f)
    val bodyPreview = when {
        view.status == SubagentStatus.RUNNING -> view.latestStepLabel
            ?: view.taskPreview.ifEmpty {
                if (view.isComputer) "正在执行桌面操控…" else "正在执行浏览器操作…"
            }
        view.taskPreview.isNotEmpty() -> view.taskPreview
        view.isComputer -> "桌面应用操控任务"
        else -> "浏览器自动化任务"
    }

    Column(
        modifier = modifier
            .fillMaxWidth()
            .clip(shape)
            .background(Card)
            .border(1.dp, borderColor, shape)
            .clickable(onClick = onClick)
            .semantics { testTagsAsResourceId = true }
            .testTag("agent.subagent.card.${execution.call?.callId ?: execution.callLocation?.eventIndex ?: 0}")
            .padding(horizontal = 12.dp, vertical = 10.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Box(
                modifier = Modifier
                    .size(26.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .background(iconBg),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = if (view.isComputer) Icons.Default.Computer else Icons.Default.Language,
                    contentDescription = null,
                    tint = iconTint,
                    modifier = Modifier.size(15.dp),
                )
            }
            Text(
                text = view.title,
                style = MaterialTheme.typography.labelLarge,
                fontWeight = FontWeight.SemiBold,
                color = TextPrimary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            SubagentStatusPill(status = view.status, label = view.statusLabel)
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(1.dp),
            ) {
                Text(
                    text = if (selected) "已打开" else "详情",
                    style = MaterialTheme.typography.labelSmall,
                    color = if (selected) Primary else TextSubtle,
                    fontWeight = FontWeight.Medium,
                )
                Icon(
                    imageVector = Icons.AutoMirrored.Filled.KeyboardArrowRight,
                    contentDescription = null,
                    tint = if (selected) Primary else TextSubtle,
                    modifier = Modifier.size(16.dp),
                )
            }
        }

        Text(
            text = bodyPreview,
            style = MaterialTheme.typography.bodySmall,
            color = TextMuted,
            maxLines = 2,
            overflow = TextOverflow.Ellipsis,
        )

        val metaPills = buildList {
            view.stepsCount?.let { add("${it} 步") }
            if (view.totalScreenshotCount > 0) add("${view.totalScreenshotCount} 张截图")
            if (view.isComputer) {
                if (view.targetApp.isNotEmpty()) add(view.targetApp)
                else if (view.platform.isNotEmpty()) add(platformDisplayName(view.platform))
                if (view.targetTitle.isNotEmpty()) add(view.targetTitle)
            } else {
                if (view.browser.isNotEmpty()) add(browserDisplayName(view.browser))
                if (view.tabGroup.isNotEmpty()) add(view.tabGroup)
                if (view.pageTitle.isNotEmpty()) add(view.pageTitle)
                else if (view.shortUrl.isNotEmpty()) add(view.shortUrl)
            }
        }
        if (metaPills.isNotEmpty()) {
            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                metaPills.forEachIndexed { idx, label ->
                    val isShotChip = label.endsWith("张截图")
                    Row(
                        modifier = Modifier
                            .clip(RoundedCornerShape(6.dp))
                            .background(if (isShotChip) PrimaryContainer else CardVariant)
                            .padding(horizontal = 7.dp, vertical = 2.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        if (isShotChip) {
                            Icon(
                                imageVector = Icons.Default.Image,
                                contentDescription = null,
                                tint = Primary,
                                modifier = Modifier.size(12.dp),
                            )
                        }
                        Text(
                            text = label,
                            style = MaterialTheme.typography.labelSmall,
                            color = if (isShotChip) Primary else TextSubtle,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun SubagentStatusPill(
    status: SubagentStatus,
    label: String,
) {
    val tint = when (status) {
        SubagentStatus.RUNNING -> Primary
        SubagentStatus.COMPLETED -> Success
        SubagentStatus.PARTIAL, SubagentStatus.INTERRUPTED -> WarningColor
        SubagentStatus.ERROR -> Danger
    }
    Row(
        modifier = Modifier
            .clip(RoundedCornerShape(999.dp))
            .background(tint.copy(alpha = 0.14f))
            .padding(horizontal = 8.dp, vertical = 2.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        when (status) {
            SubagentStatus.RUNNING -> CircularProgressIndicator(
                modifier = Modifier.size(10.dp),
                strokeWidth = 1.5.dp,
                color = tint,
            )
            SubagentStatus.COMPLETED -> Icon(
                imageVector = Icons.Default.Check,
                contentDescription = null,
                tint = tint,
                modifier = Modifier.size(12.dp),
            )
            SubagentStatus.INTERRUPTED -> Icon(
                imageVector = Icons.Default.Stop,
                contentDescription = null,
                tint = tint,
                modifier = Modifier.size(12.dp),
            )
            SubagentStatus.PARTIAL, SubagentStatus.ERROR -> Icon(
                imageVector = Icons.Default.ErrorOutline,
                contentDescription = null,
                tint = tint,
                modifier = Modifier.size(12.dp),
            )
        }
        Text(
            text = label,
            style = MaterialTheme.typography.labelSmall,
            color = tint,
            fontWeight = FontWeight.Medium,
        )
    }
}

internal fun shouldDismissSubagentDrawer(
    dragOffsetPx: Float,
    velocityPxPerSec: Float,
    drawerWidthPx: Float,
    velocityThresholdPx: Float,
): Boolean {
    if (drawerWidthPx <= 0f) return false
    val distanceThreshold = drawerWidthPx * 0.25f
    return dragOffsetPx >= distanceThreshold ||
        (dragOffsetPx > 0f && velocityPxPerSec >= velocityThresholdPx)
}

@Composable
internal fun SubagentDetailDrawerOverlay(
    visible: Boolean,
    execution: ToolExecution?,
    liveSteps: Map<Int, SubagentStep>?,
    sessionRunning: Boolean,
    activeTarget: TukaTarget,
    sessionId: String?,
    markdownRenderer: Markwon,
    onDismiss: () -> Unit,
    onOpenGallery: (List<ViewerImage>, Int) -> Unit,
) {
    if (visible) {
        BackHandler(onBack = onDismiss)
    }
    var dragOffsetX by remember { mutableFloatStateOf(0f) }
    var isDragging by remember { mutableStateOf(false) }
    LaunchedEffect(visible) {
        if (visible) {
            dragOffsetX = 0f
            isDragging = false
        }
    }
    val settledOffsetX by animateFloatAsState(
        targetValue = dragOffsetX,
        animationSpec = spring(stiffness = 600f),
        label = "subagentDrawerOffsetX",
    )
    val effectiveOffsetX = if (isDragging) dragOffsetX else settledOffsetX

    BoxWithConstraints(modifier = Modifier.fillMaxSize()) {
        val density = LocalDensity.current
        val drawerWidth = (maxWidth * 0.90f).coerceAtMost(440.dp)
        val drawerWidthPx = with(density) { drawerWidth.toPx() }.coerceAtLeast(1f)
        val velocityThresholdPx = with(density) { 600.dp.toPx() }
        val dragProgress = (effectiveOffsetX / drawerWidthPx).coerceIn(0f, 1f)
        val scrimAlpha = 0.42f * (1f - dragProgress)

        AnimatedVisibility(
            visible = visible,
            enter = fadeIn(),
            exit = fadeOut(),
        ) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .background(Color.Black.copy(alpha = scrimAlpha))
                    .clickable(
                        interactionSource = remember { MutableInteractionSource() },
                        indication = null,
                        onClick = onDismiss,
                    ),
            )
        }

        AnimatedVisibility(
            visible = visible && execution != null,
            enter = slideInHorizontally(initialOffsetX = { it }),
            exit = slideOutHorizontally(targetOffsetX = { it }),
            modifier = Modifier.align(Alignment.CenterEnd),
        ) {
            val currentExecution = execution ?: return@AnimatedVisibility
            val view = remember(currentExecution, liveSteps, sessionRunning) {
                buildSubagentExecutionView(currentExecution, liveSteps, sessionRunning)
            }
            val draggableState = rememberDraggableState { delta ->
                dragOffsetX = (dragOffsetX + delta).coerceIn(0f, drawerWidthPx)
            }
            Surface(
                color = Background,
                shadowElevation = 12.dp,
                modifier = Modifier
                    .width(drawerWidth)
                    .fillMaxHeight()
                    .offset { IntOffset(effectiveOffsetX.roundToInt(), 0) }
                    .draggable(
                        orientation = Orientation.Horizontal,
                        state = draggableState,
                        onDragStarted = { isDragging = true },
                        onDragStopped = { velocity ->
                            isDragging = false
                            if (shouldDismissSubagentDrawer(
                                    dragOffsetPx = dragOffsetX,
                                    velocityPxPerSec = velocity,
                                    drawerWidthPx = drawerWidthPx,
                                    velocityThresholdPx = velocityThresholdPx,
                                )
                            ) {
                                onDismiss()
                            } else {
                                dragOffsetX = 0f
                            }
                        },
                    )
                    .semantics { testTagsAsResourceId = true }
                    .testTag("agent.subagent.drawer"),
            ) {
                Column(
                    modifier = Modifier.fillMaxSize(),
                ) {
                    SubagentDrawerHeader(
                        view = view,
                        onClose = onDismiss,
                    )
                    HorizontalDivider(color = Border)
                    Column(
                        modifier = Modifier
                            .weight(1f)
                            .verticalScroll(rememberScrollState())
                            .padding(SpacingMd),
                        verticalArrangement = Arrangement.spacedBy(SpacingMd),
                    ) {
                        if (view.task.isNotEmpty()) {
                            SubagentTaskCard(task = view.task)
                        }
                        SubagentEnvironmentCard(view = view)
                        if (view.resolvedSteps.isNotEmpty()) {
                            SubagentStepTimelineCard(
                                steps = view.resolvedSteps,
                                galleryImages = view.galleryImages,
                                activeTarget = activeTarget,
                                sessionId = sessionId,
                                onOpenGallery = onOpenGallery,
                            )
                        }
                        if (view.errorText != null) {
                            SubagentErrorBanner(
                                interrupted = view.status == SubagentStatus.INTERRUPTED,
                                errorText = view.errorText,
                            )
                        } else if (!view.summary.isNullOrBlank()) {
                            SubagentSummaryCard(
                                summary = view.summary,
                                activeTarget = activeTarget,
                                sessionId = sessionId,
                                markdownRenderer = markdownRenderer,
                                onImageClick = { url, alt ->
                                    onOpenGallery(listOf(ViewerImage(url, alt)), 0)
                                },
                            )
                        } else if (view.status != SubagentStatus.RUNNING) {
                            Box(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clip(RoundedCornerShape(12.dp))
                                    .background(CardVariant)
                                    .border(1.dp, Border, RoundedCornerShape(12.dp))
                                    .padding(12.dp),
                            ) {
                                Text(
                                    text = "执行已结束，未收到返回结果。",
                                    style = MaterialTheme.typography.bodySmall,
                                    color = TextMuted,
                                )
                            }
                        }
                        if (view.remainingScreenshots.isNotEmpty()) {
                            SubagentScreenshotsGalleryCard(
                                screenshots = view.remainingScreenshots,
                                galleryImages = view.galleryImages,
                                activeTarget = activeTarget,
                                sessionId = sessionId,
                                onOpenGallery = onOpenGallery,
                            )
                        }
                        Spacer(modifier = Modifier.height(SpacingSm))
                    }
                }
            }
        }
    }
}

@Composable
private fun SubagentDrawerHeader(
    view: SubagentExecutionView,
    onClose: () -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .background(Card)
            .padding(start = 14.dp, end = 6.dp, top = 10.dp, bottom = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Box(
            modifier = Modifier
                .size(28.dp)
                .clip(RoundedCornerShape(8.dp))
                .background(PrimaryContainer),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                imageVector = if (view.isComputer) Icons.Default.Computer else Icons.Default.Language,
                contentDescription = null,
                tint = Primary,
                modifier = Modifier.size(16.dp),
            )
        }
        Row(
            modifier = Modifier.weight(1f),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Text(
                text = view.title,
                style = MaterialTheme.typography.titleSmall,
                fontWeight = FontWeight.SemiBold,
                color = TextPrimary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f, fill = false),
            )
            SubagentStatusPill(status = view.status, label = view.statusLabel)
            view.stepsCount?.let { count ->
                Text(
                    text = "$count 步",
                    style = MaterialTheme.typography.labelSmall,
                    color = TextSubtle,
                    modifier = Modifier
                        .clip(RoundedCornerShape(6.dp))
                        .background(CardVariant)
                        .padding(horizontal = 6.dp, vertical = 2.dp),
                )
            }
        }
        IconButton(
            onClick = onClose,
            modifier = Modifier
                .semantics { testTagsAsResourceId = true }
                .testTag("agent.subagent.drawer.close"),
        ) {
            Icon(
                imageVector = Icons.Default.Close,
                contentDescription = "关闭子代理详情",
                tint = TextMuted,
            )
        }
    }
}

@Composable
private fun SubagentSectionCard(
    title: String,
    trailing: @Composable (() -> Unit)? = null,
    content: @Composable () -> Unit,
) {
    val shape = RoundedCornerShape(12.dp)
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(Card)
            .border(1.dp, Border, shape),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(CardVariant.copy(alpha = 0.7f))
                .padding(horizontal = 12.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text(
                text = title,
                style = MaterialTheme.typography.labelMedium,
                fontWeight = FontWeight.SemiBold,
                color = TextMuted,
            )
            trailing?.invoke()
        }
        HorizontalDivider(color = Border.copy(alpha = 0.75f))
        Box(modifier = Modifier.fillMaxWidth().padding(12.dp)) {
            content()
        }
    }
}

@Composable
private fun SubagentCopyChip(
    text: String,
    label: String = "复制",
) {
    val clipboard = LocalClipboardManager.current
    var copied by remember(text) { mutableStateOf(false) }
    LaunchedEffect(copied) {
        if (copied) {
            delay(1_500)
            copied = false
        }
    }
    Row(
        modifier = Modifier
            .clip(RoundedCornerShape(6.dp))
            .clickable {
                clipboard.setText(AnnotatedString(text))
                copied = true
            }
            .padding(horizontal = 6.dp, vertical = 2.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(3.dp),
    ) {
        Icon(
            imageVector = if (copied) Icons.Default.Check else Icons.Default.ContentCopy,
            contentDescription = label,
            tint = if (copied) Success else TextSubtle,
            modifier = Modifier.size(13.dp),
        )
        Text(
            text = if (copied) "已复制" else label,
            style = MaterialTheme.typography.labelSmall,
            color = if (copied) Success else TextSubtle,
        )
    }
}

@Composable
private fun SubagentTaskCard(task: String) {
    SubagentSectionCard(
        title = "任务目标",
        trailing = { SubagentCopyChip(text = task) },
    ) {
        SelectionContainer {
            Text(
                text = task,
                style = MaterialTheme.typography.bodySmall,
                color = TextPrimary,
            )
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun SubagentEnvironmentCard(view: SubagentExecutionView) {
    val uriHandler = LocalUriHandler.current
    if (view.isComputer) {
        val hasContent = view.platform.isNotEmpty() || view.targetApp.isNotEmpty() ||
            view.targetTitle.isNotEmpty() || view.windowId != null
        if (!hasContent) return
        val shape = RoundedCornerShape(12.dp)
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .clip(shape)
                .background(Card)
                .border(1.dp, Border, shape)
                .padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                if (view.platform.isNotEmpty()) {
                    MetaTag(platformDisplayName(view.platform), primary = true)
                }
                if (view.targetApp.isNotEmpty()) {
                    MetaTag(view.targetApp)
                }
                view.windowId?.let { MetaTag("window #$it", mono = true) }
            }
            if (view.targetTitle.isNotEmpty()) {
                SelectionContainer {
                    Text(
                        text = view.targetTitle,
                        style = MaterialTheme.typography.bodySmall,
                        fontWeight = FontWeight.SemiBold,
                        color = TextPrimary,
                    )
                }
            }
        }
        return
    }

    val hasContent = view.browser.isNotEmpty() || view.profile.isNotEmpty() ||
        view.mode.isNotEmpty() || view.tabGroup.isNotEmpty() ||
        view.pageTitle.isNotEmpty() || view.currentUrl.isNotEmpty()
    if (!hasContent) return
    val shape = RoundedCornerShape(12.dp)
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(Card)
            .border(1.dp, Border, shape)
            .padding(12.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        FlowRow(
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            if (view.browser.isNotEmpty()) {
                MetaTag(browserDisplayName(view.browser), primary = true)
            }
            if (view.profile.isNotEmpty()) {
                MetaTag(view.profile)
            }
            if (view.mode.isNotEmpty()) {
                MetaTag(browserModeDisplayName(view.mode))
            }
            if (view.tabGroup.isNotEmpty()) {
                MetaTag("标签组: ${view.tabGroup}")
            }
        }
        if (view.pageTitle.isNotEmpty()) {
            SelectionContainer {
                Text(
                    text = view.pageTitle,
                    style = MaterialTheme.typography.bodySmall,
                    fontWeight = FontWeight.SemiBold,
                    color = TextPrimary,
                )
            }
        }
        if (view.currentUrl.isNotEmpty()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(8.dp))
                    .background(CardVariant)
                    .padding(horizontal = 8.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Text(
                    text = view.shortUrl.ifEmpty { view.currentUrl },
                    style = MaterialTheme.typography.labelSmall,
                    fontFamily = FontFamily.Monospace,
                    color = TextMuted,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                SubagentCopyChip(text = view.currentUrl, label = "复制")
                if (view.currentUrl.startsWith("http://") || view.currentUrl.startsWith("https://")) {
                    IconButton(
                        onClick = { runCatching { uriHandler.openUri(view.currentUrl) } },
                        modifier = Modifier.size(24.dp),
                    ) {
                        Icon(
                            imageVector = Icons.AutoMirrored.Filled.OpenInNew,
                            contentDescription = "在浏览器中打开",
                            tint = Primary,
                            modifier = Modifier.size(15.dp),
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun MetaTag(
    label: String,
    primary: Boolean = false,
    mono: Boolean = false,
) {
    Text(
        text = label,
        style = MaterialTheme.typography.labelSmall,
        fontFamily = if (mono) FontFamily.Monospace else FontFamily.Default,
        color = if (primary) Primary else TextMuted,
        fontWeight = if (primary) FontWeight.Medium else FontWeight.Normal,
        modifier = Modifier
            .clip(RoundedCornerShape(6.dp))
            .background(if (primary) PrimaryContainer else CardVariant)
            .padding(horizontal = 7.dp, vertical = 3.dp),
    )
}

@Composable
private fun SubagentStepTimelineCard(
    steps: List<SubagentStep>,
    galleryImages: List<ViewerImage>,
    activeTarget: TukaTarget,
    sessionId: String?,
    onOpenGallery: (List<ViewerImage>, Int) -> Unit,
) {
    SubagentSectionCard(
        title = "执行轨迹",
        trailing = {
            Text(
                text = "${steps.size} 步",
                style = MaterialTheme.typography.labelSmall,
                color = TextSubtle,
            )
        },
    ) {
        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
            steps.forEach { step ->
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.Top,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Text(
                        text = step.step.toString().padStart(2, '0'),
                        style = MaterialTheme.typography.labelSmall,
                        fontFamily = FontFamily.Monospace,
                        color = TextSubtle,
                        modifier = Modifier
                            .clip(RoundedCornerShape(5.dp))
                            .background(CardVariant)
                            .padding(horizontal = 6.dp, vertical = 2.dp),
                    )
                    Column(
                        modifier = Modifier.weight(1f),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        SelectionContainer {
                            Text(
                                text = step.action,
                                style = MaterialTheme.typography.bodySmall,
                                color = TextPrimary,
                            )
                        }
                        val shotPath = step.screenshotPath
                        if (isSubagentScreenshotStep(step.action) && !shotPath.isNullOrBlank()) {
                            val shotTitle = "第 ${step.step.toString().padStart(2, '0')} 步 · ${step.action}"
                            SubagentScreenshotThumbnail(
                                path = shotPath,
                                contentDescription = "$shotTitle，点击查看大图",
                                activeTarget = activeTarget,
                                sessionId = sessionId,
                                testTag = "agent.subagent.step-shot.${step.step}",
                                onClick = {
                                    val idx = galleryImages.indexOfFirst {
                                        normalizeScreenshotPathKey(it.url) == normalizeScreenshotPathKey(shotPath)
                                    }
                                    if (idx >= 0) {
                                        onOpenGallery(galleryImages, idx)
                                    } else {
                                        onOpenGallery(listOf(ViewerImage(shotPath, shotTitle)), 0)
                                    }
                                },
                            )
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun SubagentScreenshotThumbnail(
    path: String,
    contentDescription: String,
    activeTarget: TukaTarget,
    sessionId: String?,
    testTag: String,
    onClick: () -> Unit,
) {
    var aspectRatio by remember(path) { mutableStateOf<Float?>(null) }
    val shape = RoundedCornerShape(10.dp)
    StableUrlImage(
        url = path,
        activeTarget = activeTarget,
        sessionId = sessionId,
        thumbnailWidth = 720,
        contentDescription = contentDescription,
        contentScale = ContentScale.Fit,
        onIntrinsicAspectRatio = { ratio ->
            aspectRatio = ratio.coerceIn(0.45f, 3.2f)
        },
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 100.dp, max = 220.dp)
            .then(aspectRatio?.let { Modifier.aspectRatio(it, matchHeightConstraintsFirst = false) } ?: Modifier)
            .clip(shape)
            .background(CardVariant)
            .border(1.dp, Border, shape)
            .clickable(onClick = onClick)
            .semantics { testTagsAsResourceId = true }
            .testTag(testTag),
    )
}

@Composable
private fun SubagentErrorBanner(
    interrupted: Boolean,
    errorText: String,
) {
    val accent = if (interrupted) WarningColor else Danger
    val shape = RoundedCornerShape(12.dp)
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(accent.copy(alpha = 0.08f))
            .border(1.dp, accent.copy(alpha = 0.42f), shape)
            .padding(12.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Icon(
                imageVector = if (interrupted) Icons.Default.Stop else Icons.Default.ErrorOutline,
                contentDescription = null,
                tint = accent,
                modifier = Modifier.size(16.dp),
            )
            Text(
                text = if (interrupted) "任务已停止（工具返回前被中止，可能已部分执行）" else "子代理执行失败",
                style = MaterialTheme.typography.labelMedium,
                fontWeight = FontWeight.SemiBold,
                color = accent,
            )
        }
        SelectionContainer {
            Text(
                text = errorText,
                style = MaterialTheme.typography.bodySmall,
                color = if (interrupted) TextMuted else accent,
            )
        }
    }
}

@Composable
private fun SubagentSummaryCard(
    summary: String,
    activeTarget: TukaTarget,
    sessionId: String?,
    markdownRenderer: Markwon,
    onImageClick: (url: String, alt: String) -> Unit,
) {
    SubagentSectionCard(
        title = "执行总结",
        trailing = { SubagentCopyChip(text = summary) },
    ) {
        MarkdownText(
            markdown = summary,
            renderer = markdownRenderer,
            activeTarget = activeTarget,
            sessionId = sessionId,
            onImageClick = onImageClick,
        )
    }
}

@Composable
private fun SubagentScreenshotsGalleryCard(
    screenshots: List<String>,
    galleryImages: List<ViewerImage>,
    activeTarget: TukaTarget,
    sessionId: String?,
    onOpenGallery: (List<ViewerImage>, Int) -> Unit,
) {
    SubagentSectionCard(
        title = "页面截图（${screenshots.size}）",
    ) {
        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
            screenshots.forEachIndexed { idx, path ->
                val fileName = path.replace('\\', '/').substringAfterLast('/').ifBlank { "页面截图 ${idx + 1}" }
                SubagentScreenshotThumbnail(
                    path = path,
                    contentDescription = "$fileName，点击查看大图",
                    activeTarget = activeTarget,
                    sessionId = sessionId,
                    testTag = "agent.subagent.gallery-shot.$idx",
                    onClick = {
                        val galleryIndex = galleryImages.indexOfFirst {
                            normalizeScreenshotPathKey(it.url) == normalizeScreenshotPathKey(path)
                        }
                        if (galleryIndex >= 0) {
                            onOpenGallery(galleryImages, galleryIndex)
                        } else {
                            onOpenGallery(listOf(ViewerImage(path, fileName)), 0)
                        }
                    },
                )
            }
        }
    }
}
