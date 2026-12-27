@file:OptIn(ExperimentalComposeUiApi::class)

package com.arloor.tuka.feature.agent

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.automirrored.filled.OpenInNew
import androidx.compose.material.icons.filled.Check
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.material.icons.filled.ArrowDownward
import androidx.compose.material.icons.filled.Code
import androidx.compose.material.icons.filled.Computer
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.ErrorOutline
import androidx.compose.material.icons.filled.Image
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.Language
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Stop
import com.arloor.tuka.core.agent.AgentUsage
import kotlinx.coroutines.launch
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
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
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import com.arloor.tuka.core.agent.AgentEvent
import com.arloor.tuka.core.agent.ImageDimension
import com.arloor.tuka.core.agent.TukaTarget
import com.arloor.tuka.ui.Background
import com.arloor.tuka.ui.Border
import com.arloor.tuka.ui.Card
import com.arloor.tuka.ui.CardVariant
import com.arloor.tuka.ui.Danger
import com.arloor.tuka.ui.LoadingSpinner
import com.arloor.tuka.ui.LocalStockColors
import com.arloor.tuka.ui.Primary
import com.arloor.tuka.ui.PrimaryContainer
import com.arloor.tuka.ui.SpacingMd
import com.arloor.tuka.ui.SpacingSm
import com.arloor.tuka.ui.SpacingXs
import com.arloor.tuka.ui.Success
import com.arloor.tuka.ui.TextMuted
import com.arloor.tuka.ui.TextPrimary
import com.arloor.tuka.ui.TextSubtle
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
    name == "browser_agent" || name == "computer_agent" || name == "coding_agent"

internal data class CodingSessionSnapshot(
    val events: List<AgentEvent> = emptyList(),
    val model: String = "",
    val changedFiles: List<String> = emptyList(),
    val usage: AgentUsage? = null,
    val status: String = "",
    val taskId: String? = null,
    val running: Boolean = false,
)

internal typealias CodingSessionSource =
    (TukaTarget, String, String) -> kotlinx.coroutines.flow.Flow<Result<CodingSessionSnapshot>>

data class CodingProgress(
    val subagentSessionId: String = "",
    val usage: JsonObject? = null,
    val compaction: JsonObject? = null,
    val action: String = "",
    val model: String = "",
)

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
    EXPIRED,
    COMPLETED,
    PARTIAL,
    INTERRUPTED,
    ERROR,
}

internal data class SubagentExecutionView(
    val toolName: String,
    val isComputer: Boolean,
    val isCoding: Boolean,
    val subagentSessionId: String?,
    val model: String,
    val changedFiles: List<String>,
    val usageSummary: String?,
    val cacheHitPercent: Int?,
    val compactionLabel: String?,
    val compactionIsError: Boolean,
    val codingStepPreview: String?,
    val codingDetails: List<String>,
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
    val activeBackgroundTaskId: String? = null,
    val activeBackgroundStatus: String = "",
    val resolvedSteps: List<SubagentStep>,
    val remainingScreenshots: List<String>,
    val totalScreenshotCount: Int,
    val galleryImages: List<ViewerImage>,
)

internal fun backgroundTaskId(result: JsonElement?): String? {
    val obj = result as? JsonObject ?: return null
    val active = (obj["background"] == JsonPrimitive(true) && obj["completed"] == JsonPrimitive(false)) ||
        (obj["notification"] == JsonPrimitive("automatic") && obj["completed"] != JsonPrimitive(true))
    if (!active) return null
    return (obj["task_id"] as? JsonPrimitive)?.takeIf { it.isString }?.content?.trim()?.ifEmpty { null }
}

internal fun activeBackgroundSubagentTaskId(result: JsonElement?): String? = backgroundTaskId(result)

internal fun activeBackgroundSubagentStatus(result: JsonElement?): String {
    if (activeBackgroundSubagentTaskId(result) == null) return ""
    return (result as? JsonObject)?.stringField("status").orEmpty()
}

data class SubagentTaskUpdate(
    val invocationId: String? = null,
    val callId: String = "",
    val taskId: String? = null,
    val status: String,
    val completed: Boolean,
    val result: JsonElement? = null,
    val revision: Long = 0,
)

internal fun lookupSubagentTaskUpdate(
    cache: Map<String, SubagentTaskUpdate>,
    invocationId: String?,
    callId: String?,
    taskId: String?,
): SubagentTaskUpdate? {
    if (cache.isEmpty()) return null
    val tid = taskId?.trim().orEmpty()
    if (tid.isNotEmpty()) {
        cache["task:$tid"]?.let { return it }
    }
    val cid = callId?.trim().orEmpty()
    val inv = invocationId?.trim().orEmpty()
    if (cid.isNotEmpty()) {
        if (inv.isNotEmpty()) {
            cache["call:$inv::$cid"]?.let { return it }
        }
        val byCall = cache["call::$cid"]
        if (byCall != null && (inv.isEmpty() || byCall.invocationId.isNullOrBlank() || byCall.invocationId == inv)) {
            return byCall
        }
    }
    return null
}

internal fun recordSubagentTaskUpdate(
    existing: Map<String, SubagentTaskUpdate>,
    update: SubagentTaskUpdate,
): Map<String, SubagentTaskUpdate> {
    val cid = update.callId.trim()
    val tid = update.taskId?.trim().orEmpty()
    val inv = update.invocationId?.trim().orEmpty()
    if (cid.isEmpty() && tid.isEmpty()) return existing
    val prior = lookupSubagentTaskUpdate(existing, inv.ifEmpty { null }, cid.ifEmpty { null }, tid.ifEmpty { null })
    if (prior != null && ((!update.completed && prior.completed) ||
            (prior.revision > update.revision && (!update.completed || update.revision > 0)))) {
        return existing
    }
    val normalized = update.copy(
        invocationId = inv.ifEmpty { prior?.invocationId },
        callId = cid.ifEmpty { prior?.callId.orEmpty() },
        taskId = tid.ifEmpty { prior?.taskId },
    )
    val next = existing.toMutableMap()
    normalized.taskId?.takeIf { it.isNotEmpty() }?.let { next["task:$it"] = normalized }
    if (normalized.callId.isNotEmpty()) {
        normalized.invocationId?.takeIf { it.isNotEmpty() }?.let {
            next["call:$it::${normalized.callId}"] = normalized
        }
        next["call::${normalized.callId}"] = normalized
    }
    return next
}

internal fun materializeSubagentTaskResult(
    existingResult: JsonElement?,
    update: SubagentTaskUpdate,
): JsonElement {
    val existing = existingResult as? JsonObject
    if (existing != null && update.revision > 0 && (existing.longField("revision") ?: 0) > update.revision) {
        return existing
    }
    if (update.completed) {
        val childId = existing?.get("subagent_session_id")
        if (childId != null && update.result is JsonObject && "subagent_session_id" !in update.result) {
            return JsonObject(update.result + ("subagent_session_id" to childId))
        }
        return update.result ?: run {
            val prev = existingResult as? JsonObject
            val map = prev?.toMutableMap() ?: mutableMapOf()
            map.remove("notification")
            update.taskId?.takeIf { it.isNotBlank() }?.let { tid ->
                if ("task_id" !in map) map["task_id"] = JsonPrimitive(tid)
            }
            map["background"] = JsonPrimitive(true)
            map["completed"] = JsonPrimitive(true)
            map["status"] = JsonPrimitive(update.status)
            JsonObject(map)
        }
    }
    val prev = existingResult as? JsonObject ?: return existingResult ?: JsonObject(emptyMap())
    val revision = prev.longField("revision") ?: 0
    if (activeBackgroundSubagentTaskId(prev) == null || revision > update.revision) return prev
    val incoming = update.result as? JsonObject
    if (incoming != null && revision == update.revision &&
        (prev.intField("steps") ?: 0) > (incoming.intField("steps") ?: 0)
    ) return prev
    val map = prev.toMutableMap()
    if (incoming != null) map.putAll(incoming)
    map["revision"] = JsonPrimitive(update.revision)
    map["status"] = JsonPrimitive(update.status)
    update.taskId?.takeIf { it.isNotBlank() }?.let { tid ->
        if ("task_id" !in map) map["task_id"] = JsonPrimitive(tid)
    }
    return JsonObject(map)
}

internal fun activeBackgroundSubagentIds(
    events: List<AgentEvent>,
    cachedUpdates: Map<String, SubagentTaskUpdate> = emptyMap(),
): Set<String> = buildSet {
    for (event in events) {
        for (part in event.parts) {
            if (!part.isToolResult || !isSubagentToolName(part.name)) continue
            val taskId = activeBackgroundSubagentTaskId(part.result) ?: continue
            if (lookupSubagentTaskUpdate(cachedUpdates, event.invocationId, part.callId, taskId)?.completed != true) add(taskId)
        }
    }
}

internal fun applySubagentTaskUpdateToEvents(
    events: List<AgentEvent>,
    invocationId: String?,
    callId: String,
    taskId: String?,
    status: String,
    completed: Boolean,
    result: JsonElement?,
    revision: Long = 0,
): List<AgentEvent> {
    if (callId.isBlank() && taskId.isNullOrBlank()) return events
    val update = SubagentTaskUpdate(
        invocationId = invocationId,
        callId = callId,
        taskId = taskId,
        status = status,
        completed = completed,
        result = result,
        revision = revision,
    )
    var changed = false
    val updated = events.map { event ->
        if (!invocationId.isNullOrBlank() &&
            !event.invocationId.isNullOrBlank() &&
            event.invocationId != invocationId
        ) {
            return@map event
        }
        var eventChanged = false
        val nextParts = event.parts.map { part ->
            if (!part.isToolResult || !isSubagentToolName(part.name)) {
                return@map part
            }
            val matchedCall = callId.isNotBlank() && part.callId == callId
            val matchedTask = !taskId.isNullOrBlank() && activeBackgroundSubagentTaskId(part.result) == taskId
            if (!matchedCall && !matchedTask) {
                return@map part
            }
            val next = materializeSubagentTaskResult(part.result, update)
            if (next == part.result) return@map part
            eventChanged = true
            part.copy(result = next)
        }
        if (!eventChanged) {
            event
        } else {
            changed = true
            event.copy(parts = nextParts)
        }
    }
    return if (changed) updated else events
}

private fun formatCompactTokenNumber(tokens: Long): String = when {
    tokens >= 1_000_000L -> String.format(java.util.Locale.US, "%.2fM", tokens / 1_000_000.0)
    tokens >= 1_000L -> String.format(java.util.Locale.US, "%.1fk", tokens / 1_000.0).removeSuffix(".0k").let {
        if (it.endsWith("k")) it else "${it}k"
    }
    else -> tokens.toString()
}

internal fun formatSubagentUsageSummary(usageObj: JsonObject?): Pair<String, Int?>? {
    if (usageObj == null) return null
    val input = usageObj.longField("inputTokens") ?: usageObj.longField("input_tokens") ?: 0L
    val output = usageObj.longField("outputTokens") ?: usageObj.longField("output_tokens") ?: 0L
    val thinking = usageObj.longField("thinkingTokens") ?: usageObj.longField("thinking_tokens") ?: 0L
    val cached = usageObj.longField("cachedTokens") ?: usageObj.longField("cached_tokens") ?: 0L
    val total = usageObj.longField("totalTokens") ?: usageObj.longField("total_tokens") ?: 0L
    if (input <= 0L && output <= 0L && thinking <= 0L && cached <= 0L && total <= 0L) return null
    val parts = mutableListOf<String>()
    if (input > 0L) parts += "↑ ${formatCompactTokenNumber(input)}"
    if (output > 0L) parts += "↓ ${formatCompactTokenNumber(output)}"
    if (thinking > 0L) parts += "思考 ${formatCompactTokenNumber(thinking)}"
    if (parts.isEmpty() && total > 0L) parts += "${formatCompactTokenNumber(total)} tok"
    val cachePct = if (input > 0L && cached > 0L) {
        ((cached * 100.0) / input).toInt().coerceIn(0, 100)
    } else null
    if (cached > 0L) parts += "缓存 ${formatCompactTokenNumber(cached)}"
    return parts.joinToString(" ") to cachePct
}

internal fun formatSubagentCompactionLabel(compactionObj: JsonObject?, running: Boolean): Pair<String, Boolean>? {
    if (compactionObj == null) return null
    val status = compactionObj.stringField("status")
    if (status !in setOf("compacting", "completed", "failed")) return null
    val count = compactionObj.intField("count")?.coerceAtLeast(1) ?: 1
    val before = compactionObj.longField("budgetBefore") ?: 0L
    val after = compactionObj.longField("budgetAfter") ?: 0L
    return when (status) {
        "compacting" -> (if (running) "压缩上下文中…" else "上下文压缩已中断") to false
        "failed" -> "压缩失败" to true
        else -> {
            val label = if (before > 0L && after > 0L) {
                "已压缩 $count 次 · ${formatCompactTokenNumber(before)}→${formatCompactTokenNumber(after)}"
            } else {
                "已压缩 $count 次"
            }
            label to false
        }
    }
}

internal fun buildSubagentExecutionView(
    execution: ToolExecution,
    liveSteps: Map<Int, SubagentStep>?,
    sessionRunning: Boolean,
    taskLabels: Map<String, String> = emptyMap(),
): SubagentExecutionView {
    val toolName = execution.call?.name ?: execution.result?.name ?: "browser_agent"
    val isComputer = toolName == "computer_agent"
    val isCoding = toolName == "coding_agent"
    val title = if (isCoding) "编码子代理" else if (isComputer) "桌面操控子代理" else "浏览器子代理"
    val argsObj = execution.call?.args as? JsonObject
    val resObj = execution.result?.result as? JsonObject

    val bgTaskId = activeBackgroundSubagentTaskId(resObj)
    val bgActive = bgTaskId != null
    val coding = execution.coding
    val childId = resObj?.stringField("subagent_session_id")?.takeIf { it.isNotBlank() }
        ?: resObj?.stringField("subagentSessionId")?.takeIf { it.isNotBlank() }
        ?: coding?.subagentSessionId?.takeIf { it.isNotBlank() }
    val bgStatus = if (bgActive) activeBackgroundSubagentStatus(resObj) else coding?.action.orEmpty()
    val model = resObj?.stringField("model")?.takeIf { it.isNotBlank() && it != "selected" }
        ?: coding?.model?.takeIf { it.isNotBlank() && it != "selected" }
        ?: ""
    val changedFiles = (resObj?.get("changed_files") as? JsonArray)
        ?.mapNotNull { (it as? JsonPrimitive)?.contentOrNull?.trim()?.takeIf { s -> s.isNotEmpty() } }
        .orEmpty()

    val completed = execution.result != null
    val done = !bgActive && (completed || !sessionRunning)
    val liveMetrics = coding.takeIf { bgActive || !completed }
    val usageObj = liveMetrics?.usage ?: (resObj?.get("usage") as? JsonObject) ?: coding?.usage
    val formattedUsage = formatSubagentUsageSummary(usageObj)
    val compactionObj = if (done) {
        (resObj?.get("compaction") as? JsonObject) ?: coding?.compaction
    } else {
        liveMetrics?.compaction ?: (resObj?.get("compaction") as? JsonObject) ?: coding?.compaction
    }
    val formattedCompaction = formatSubagentCompactionLabel(compactionObj, running = !done)

    val codingDetails = buildList {
        if (isCoding) {
            if (changedFiles.isNotEmpty()) add("修改 ${changedFiles.size} 个文件")
            usageObj?.longField("totalTokens")?.takeIf { it > 0L }?.let { add("$it tokens") }
            formattedCompaction?.first?.let { add(it) }
        }
    }
    val resStatus = if (bgActive) "" else resObj?.stringField("status").orEmpty()
    val rawErrorText = if (bgActive) {
        null
    } else {
        resObj?.get("error")?.let { elem ->
            (elem as? JsonPrimitive)?.contentOrNull ?: elem.toString()
        }?.takeIf { it.isNotBlank() }
    }
    val stopReason = if (bgActive) "" else resObj?.stringField("stop_reason").orEmpty()
    val interrupted = !bgActive && (
        (done && !completed) ||
            resStatus.equals("cancelled", ignoreCase = true) ||
            resStatus.equals("interrupted", ignoreCase = true) ||
            stopReason.equals("cancelled", ignoreCase = true) ||
            stopReason.equals("user_steer", ignoreCase = true) ||
            stopReason.equals("human_takeover", ignoreCase = true) ||
            stopReason.equals("run_stopped", ignoreCase = true) ||
            stopReason.equals("permission_revoked", ignoreCase = true) ||
            stopReason.equals("daemon_restarted", ignoreCase = true) ||
            stopReason.equals("daemon_shutdown", ignoreCase = true) ||
            stopReason.equals("unconfirmed_receipt", ignoreCase = true) ||
            (rawErrorText != null && (rawErrorText.contains("cancelled", ignoreCase = true) || rawErrorText.contains("canceled", ignoreCase = true)))
        )
    val isError = !bgActive && !interrupted && (rawErrorText != null || resStatus.equals("failed", ignoreCase = true))
    val errorText = if (isError && rawErrorText == null) {
        resObj?.stringField("summary")?.takeIf { it.isNotBlank() } ?: "子代理执行失败"
    } else {
        rawErrorText
    }
    val isPartial = !bgActive && (
        resObj?.boolField("partial") == true ||
            resStatus.equals("partial", ignoreCase = true) ||
            resStatus.equals("timed_out", ignoreCase = true)
        )

    @Suppress("UNUSED_VARIABLE")
    val unusedLabels = taskLabels
    val status = when {
        resStatus == "expired" -> SubagentStatus.EXPIRED
        !done -> SubagentStatus.RUNNING
        interrupted -> SubagentStatus.INTERRUPTED
        isError -> SubagentStatus.ERROR
        isPartial -> SubagentStatus.PARTIAL
        else -> SubagentStatus.COMPLETED
    }
    val statusLabel = when (status) {
        SubagentStatus.EXPIRED -> "记录已过期"
        SubagentStatus.RUNNING -> when (bgStatus) {
            "queued" -> "排队中"
            "cancelling" -> "正在停止"
            else -> "运行中"
        }
        SubagentStatus.INTERRUPTED -> "已停止"
        SubagentStatus.ERROR -> "执行失败"
        SubagentStatus.PARTIAL -> "部分完成"
        SubagentStatus.COMPLETED -> "已完成"
    }

    val task = argsObj?.stringField("task").orEmpty().trim()
    val taskPreview = task.lineSequence().firstOrNull()?.trim()?.take(120).orEmpty()

    val resolvedSteps = resolveSubagentSteps(liveSteps, execution.result?.result)
    val latest = resolvedSteps.lastOrNull()
    val stepsFromRes = resObj?.intField("steps") ?: resObj?.intField("step") ?: 0
    val maxSteps = maxOf(stepsFromRes, latest?.step ?: 0)
    val action = when {
        latest != null && latest.step >= stepsFromRes -> latest.action
        bgActive -> resObj?.stringField("action")?.takeIf { it.isNotEmpty() }
        else -> null
    }
    val latestStepLabel = if (action != null && maxSteps > 0) {
        "第 ${maxSteps.toString().padStart(2, '0')} 步 · $action"
    } else action
    val stepsCount = maxSteps.takeIf { it > 0 }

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

    val summary = if (!bgActive && resObj != null && errorText == null) {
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

    val codingStepPreview = if (isCoding) {
        val lastRecordAction = (resObj?.get("step_records") as? JsonArray)
            ?.lastOrNull()?.let { (it as? JsonObject)?.stringField("action") }
            ?.takeIf { it.isNotBlank() }
        val rawStep = if (done) {
            lastRecordAction ?: latest?.action
        } else {
            latest?.action ?: resObj?.stringField("action")?.takeIf { it.isNotBlank() } ?: lastRecordAction
        }
        when (rawStep) {
            "queued", "running" -> if (done) null else if (rawStep == "queued") "排队中" else "正在后台运行编码子代理"
            null -> if (!done) "正在后台运行编码子代理" else null
            else -> rawStep
        }
    } else null

    return SubagentExecutionView(
        toolName = toolName,
        isComputer = isComputer,
        isCoding = isCoding,
        subagentSessionId = childId,
        model = model,
        changedFiles = changedFiles,
        usageSummary = formattedUsage?.first,
        cacheHitPercent = formattedUsage?.second,
        compactionLabel = formattedCompaction?.first,
        compactionIsError = formattedCompaction?.second == true,
        codingStepPreview = codingStepPreview,
        codingDetails = codingDetails,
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
        activeBackgroundTaskId = bgTaskId,
        activeBackgroundStatus = bgStatus,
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
    val taskLabels = LocalTaskLabels.current
    val view = remember(execution, liveSteps, sessionRunning, taskLabels) {
        buildSubagentExecutionView(execution, liveSteps, sessionRunning, taskLabels)
    }
    val shape = RoundedCornerShape(14.dp)
    val borderColor = if (selected) Primary.copy(alpha = 0.65f) else Border
    val iconTint = when (view.status) {
        SubagentStatus.ERROR -> Danger
        SubagentStatus.EXPIRED, SubagentStatus.INTERRUPTED, SubagentStatus.PARTIAL -> WarningColor
        else -> Primary
    }
    val iconBg = iconTint.copy(alpha = 0.12f)
    val bodyPreview = when {
        view.isCoding -> view.taskPreview.ifEmpty { "编码任务" }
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
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Box(
                modifier = Modifier
                    .size(26.dp)
                    .clip(RoundedCornerShape(8.dp))
                    .background(iconBg),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    imageVector = if (view.isCoding) Icons.Default.Code else if (view.isComputer) Icons.Default.Computer else Icons.Default.Language,
                    contentDescription = null,
                    tint = iconTint,
                    modifier = Modifier.size(15.dp),
                )
            }
            Row(
                modifier = Modifier.weight(1f),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Text(
                    text = view.title,
                    style = MaterialTheme.typography.labelLarge,
                    fontWeight = FontWeight.SemiBold,
                    color = TextPrimary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                if (view.model.isNotEmpty()) {
                    val shortModel = if (view.model.length > 20) view.model.take(19) + "…" else view.model
                    Text(
                        text = shortModel,
                        style = MaterialTheme.typography.labelSmall,
                        color = TextSubtle,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier
                            .clip(RoundedCornerShape(5.dp))
                            .background(CardVariant)
                            .padding(horizontal = 6.dp, vertical = 1.dp),
                    )
                }
            }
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

        if (view.usageSummary != null || view.compactionLabel != null) {
            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                view.usageSummary?.let { summary ->
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Text(
                            text = summary,
                            style = MaterialTheme.typography.labelSmall,
                            color = TextSubtle,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        view.cacheHitPercent?.let { pct ->
                            val high = pct >= 50
                            Text(
                                text = "$pct%",
                                style = MaterialTheme.typography.labelSmall.copy(fontWeight = FontWeight.Medium),
                                color = if (high) Success else TextSubtle,
                                modifier = Modifier
                                    .clip(RoundedCornerShape(999.dp))
                                    .background(if (high) Success.copy(alpha = 0.12f) else CardVariant)
                                    .padding(horizontal = 5.dp, vertical = 1.dp),
                            )
                        }
                    }
                }
                view.compactionLabel?.let { label ->
                    val tint = if (view.compactionIsError) WarningColor else TextSubtle
                    Text(
                        text = label,
                        style = MaterialTheme.typography.labelSmall,
                        color = tint,
                        modifier = Modifier
                            .clip(RoundedCornerShape(999.dp))
                            .background(tint.copy(alpha = 0.10f))
                            .padding(horizontal = 6.dp, vertical = 1.dp),
                    )
                }
            }
        }

        val metaPills = buildList {
            view.stepsCount?.let { add("${it} 步") }
            if (view.isCoding && view.changedFiles.isNotEmpty()) {
                add("改动 ${view.changedFiles.size} 个文件")
            }
            if (view.totalScreenshotCount > 0) add("${view.totalScreenshotCount} 张截图")
            if (view.isComputer) {
                if (view.targetApp.isNotEmpty()) add(view.targetApp)
                else if (view.platform.isNotEmpty()) add(platformDisplayName(view.platform))
                if (view.targetTitle.isNotEmpty()) add(view.targetTitle)
            } else if (!view.isCoding) {
                if (view.browser.isNotEmpty()) add(browserDisplayName(view.browser))
                if (view.tabGroup.isNotEmpty()) add(view.tabGroup)
                if (view.pageTitle.isNotEmpty()) add(view.pageTitle)
                else if (view.shortUrl.isNotEmpty()) add(view.shortUrl)
            }
        }
        if (metaPills.isNotEmpty() || !view.codingStepPreview.isNullOrBlank()) {
            FlowRow(
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                metaPills.forEach { label ->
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
                view.codingStepPreview?.takeIf { it.isNotBlank() }?.let { stepText ->
                    Text(
                        text = stepText,
                        style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                        color = TextSubtle,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.padding(vertical = 2.dp),
                    )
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
        SubagentStatus.EXPIRED, SubagentStatus.PARTIAL, SubagentStatus.INTERRUPTED -> WarningColor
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
            SubagentStatus.RUNNING -> LoadingSpinner(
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
            SubagentStatus.EXPIRED, SubagentStatus.PARTIAL, SubagentStatus.ERROR -> Icon(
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

@Composable
internal fun SubagentDetailFullScreen(
    codingSession: CodingSessionSource?,
    onOpenFile: (String, String, String) -> Unit,
    execution: ToolExecution,
    liveSteps: Map<Int, SubagentStep>?,
    sessionRunning: Boolean,
    activeTarget: TukaTarget,
    sessionId: String?,
    markdownRenderer: Markwon,
    imageDimensions: Map<String, ImageDimension>,
    onDismiss: () -> Unit,
    onOpenGallery: (List<ViewerImage>, Int) -> Unit,
    onStopBackgroundTask: ((String) -> Unit)? = null,
) {
    val taskLabels = LocalTaskLabels.current
    val view = remember(execution, liveSteps, sessionRunning, taskLabels) {
        buildSubagentExecutionView(execution, liveSteps, sessionRunning, taskLabels)
    }
    val lightSystemBars = !LocalStockColors.current.isDark
    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(
            usePlatformDefaultWidth = false,
            decorFitsSystemWindows = false,
        ),
    ) {
        FullScreenDialogWindow(lightSystemBars = lightSystemBars)
        Column(
            modifier = Modifier
                .fillMaxSize()
                .background(Background)
                .semantics { testTagsAsResourceId = true }
                .testTag("agent.subagent.detail"),
        ) {
            SubagentDetailTopBar(
                view = view,
                onBack = onDismiss,
                onStopBackgroundTask = onStopBackgroundTask,
            )
            HorizontalDivider(color = Border)
            if (view.isCoding && view.subagentSessionId != null && sessionId != null && codingSession != null) {
                CodingTimeline(view, activeTarget, sessionId, view.subagentSessionId, codingSession,
                    markdownRenderer, imageDimensions, onOpenGallery, onOpenFile)
            } else Column(
                modifier = Modifier
                    .weight(1f)
                    .verticalScroll(rememberScrollState())
                    .navigationBarsPadding()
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
                        imageDimensions = imageDimensions,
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

@Composable
private fun SubagentDetailTopBar(
    view: SubagentExecutionView,
    onBack: () -> Unit,
    onStopBackgroundTask: ((String) -> Unit)? = null,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .background(Card)
            .statusBarsPadding()
            .padding(start = 4.dp, end = 12.dp, top = 6.dp, bottom = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        IconButton(
            onClick = onBack,
            modifier = Modifier
                .semantics { testTagsAsResourceId = true }
                .testTag("agent.subagent.detail.back"),
        ) {
            Icon(
                imageVector = Icons.AutoMirrored.Filled.ArrowBack,
                contentDescription = "返回对话",
                tint = TextPrimary,
            )
        }
        Box(
            modifier = Modifier
                .size(28.dp)
                .clip(RoundedCornerShape(8.dp))
                .background(PrimaryContainer),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                imageVector = if (view.isCoding) Icons.Default.Code else if (view.isComputer) Icons.Default.Computer else Icons.Default.Language,
                contentDescription = null,
                tint = Primary,
                modifier = Modifier.size(16.dp),
            )
        }
        Text(
            text = view.title,
            style = MaterialTheme.typography.titleMedium,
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
        val bgTaskId = view.activeBackgroundTaskId
        if (bgTaskId != null && onStopBackgroundTask != null) {
            TextButton(
                onClick = { onStopBackgroundTask(bgTaskId) },
                enabled = view.activeBackgroundStatus != "cancelling",
            ) {
                Text(if (view.activeBackgroundStatus == "cancelling") "停止中…" else "停止")
            }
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
            aspectRatio = ratio.takeIf { it.isFinite() && it > 0f }
        },
        modifier = Modifier
            .fillMaxWidth()
            .boundedAspectRatioHeight(
                aspectRatio = aspectRatio,
                minHeight = 100.dp,
                maxHeight = 220.dp,
            )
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
    imageDimensions: Map<String, ImageDimension>,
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
            imageDimensions = imageDimensions,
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

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun CodingTimeline(
    view: SubagentExecutionView,
    target: TukaTarget,
    parentId: String,
    childId: String,
    source: CodingSessionSource,
    markdownRenderer: Markwon,
    imageDimensions: Map<String, ImageDimension>,
    onOpenGallery: (List<ViewerImage>, Int) -> Unit,
    onOpenFile: (String, String, String) -> Unit,
) {
    val scope = rememberCoroutineScope()
    val running = view.status == SubagentStatus.RUNNING
    var snapshot by remember(target, parentId, childId) { mutableStateOf(CodingSessionSnapshot()) }
    var loading by remember(target, parentId, childId) { mutableStateOf(true) }
    var failed by remember(childId) { mutableStateOf(false) }
    var retry by remember(childId) { mutableStateOf(0) }
    var showChangedFiles by remember(childId) { mutableStateOf(false) }
    LaunchedEffect(target, parentId, childId, running, retry) {
        failed = false
        loading = true
        source(target, parentId, childId).collect { result ->
            loading = false
            result.onSuccess { snapshot = it }.onFailure { failed = true }
        }
    }
    val events = snapshot.events
    val partial = events.lastOrNull()?.takeIf { it.partial && !it.isUser }
    val stableEvents = if (partial == null) events else {
        val prefix = (events as? StreamingEvents)?.history ?: events.subList(0, events.lastIndex)
        remember(prefix) { prefix }
    }
    val tailTools = partial?.parts?.withIndex()?.filter { it.value.isToolCall || it.value.isToolResult }
    val toolExecutions = remember(stableEvents, partial?.invocationId, tailTools) {
        buildToolExecutionIndex(events)
    }
    val listState = rememberLazyListState()
    val markdownCache = remember(markdownRenderer, childId, target.id) {
        ChatMarkdownCache(markdownRenderer, listState)
    }
    DisposableEffect(markdownCache) {
        onDispose { markdownCache.trim() }
    }
    val chatWindow = remember(markdownCache) { ChatWindow() }
    val timelineRows = rememberChatRows(events, stableEvents, toolExecutions, running, chatWindow.layouts)
    IndexVisibleReplies(
        window = chatWindow,
        events = stableEvents,
        rows = timelineRows,
        state = listState,
        cache = markdownCache,
        initialEvent = stableEvents.size,
        restored = true,
    )
    val expanded = remember(childId) { mutableStateMapOf<String, Boolean>() }
    var followBottom by remember(childId) { mutableStateOf(true) }
    val isAtBottom = !listState.canScrollForward
    LaunchedEffect(listState.isScrollInProgress, isAtBottom) {
        if (listState.isScrollInProgress) {
            followBottom = isAtBottom
        }
    }
    LaunchedEffect(timelineRows.size, events.lastOrNull()?.parts?.size, running) {
        if (running && followBottom && timelineRows.isNotEmpty()) {
            listState.scrollToItem(timelineRows.size)
        }
    }

    val effectiveModel = view.model.ifBlank { snapshot.model }
    val effectiveChangedFiles = view.changedFiles.ifEmpty { snapshot.changedFiles }
    val effectiveUsage = view.usageSummary ?: snapshot.usage?.let { u ->
        val parts = buildList {
            if (u.inputTokens > 0) add("↑ ${formatCompactTokenNumber(u.inputTokens.toLong())}")
            if (u.outputTokens > 0) add("↓ ${formatCompactTokenNumber(u.outputTokens.toLong())}")
            if (u.thinkingTokens > 0) add("思考 ${formatCompactTokenNumber(u.thinkingTokens.toLong())}")
            if (u.cachedTokens > 0) add("缓存 ${formatCompactTokenNumber(u.cachedTokens.toLong())}")
            if (isEmpty() && u.totalTokens > 0) add("${formatCompactTokenNumber(u.totalTokens.toLong())} tok")
        }
        parts.takeIf { it.isNotEmpty() }?.joinToString(" ")
    }

    Box(modifier = Modifier.fillMaxSize()) {
        LazyColumn(
            state = listState,
            modifier = Modifier.fillMaxSize().navigationBarsPadding().padding(horizontal = SpacingMd),
            verticalArrangement = Arrangement.spacedBy(SpacingSm),
        ) {
            item(key = "coding:header") {
                val cardShape = RoundedCornerShape(12.dp)
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(top = SpacingSm)
                        .clip(cardShape)
                        .background(Card)
                        .border(1.dp, Border, cardShape)
                        .padding(12.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(
                            text = view.taskPreview.ifBlank { "编码子会话" },
                            style = MaterialTheme.typography.titleSmall,
                            fontWeight = FontWeight.SemiBold,
                            color = TextPrimary,
                            maxLines = 2,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f),
                        )
                        IconButton(
                            onClick = { retry++ },
                            modifier = Modifier.size(28.dp),
                        ) {
                            Icon(
                                imageVector = Icons.Default.Refresh,
                                contentDescription = "刷新编码子会话",
                                tint = TextSubtle,
                                modifier = Modifier.size(16.dp),
                            )
                        }
                    }
                    FlowRow(
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        if (effectiveModel.isNotEmpty()) {
                            MetaTag(effectiveModel, primary = true)
                        }
                        view.stepsCount?.let { MetaTag("$it 步") }
                        if (effectiveChangedFiles.isNotEmpty()) {
                            Row(
                                modifier = Modifier
                                    .clip(RoundedCornerShape(6.dp))
                                    .background(PrimaryContainer.copy(alpha = 0.55f))
                                    .clickable { showChangedFiles = !showChangedFiles }
                                    .padding(horizontal = 7.dp, vertical = 3.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(2.dp),
                            ) {
                                Text(
                                    text = "改动 ${effectiveChangedFiles.size} 个文件",
                                    style = MaterialTheme.typography.labelSmall,
                                    color = Primary,
                                    fontWeight = FontWeight.Medium,
                                )
                                Icon(
                                    imageVector = if (showChangedFiles) Icons.Default.KeyboardArrowDown else Icons.AutoMirrored.Filled.KeyboardArrowRight,
                                    contentDescription = null,
                                    tint = Primary,
                                    modifier = Modifier.size(13.dp),
                                )
                            }
                        }
                        if (!effectiveUsage.isNullOrBlank()) {
                            MetaTag(effectiveUsage, mono = true)
                        }
                        view.compactionLabel?.let { MetaTag(it) }
                    }
                    if (showChangedFiles && effectiveChangedFiles.isNotEmpty()) {
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clip(RoundedCornerShape(8.dp))
                                .background(CardVariant)
                                .padding(8.dp),
                            verticalArrangement = Arrangement.spacedBy(3.dp),
                        ) {
                            effectiveChangedFiles.forEach { filePath ->
                                Text(
                                    text = filePath,
                                    style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace),
                                    color = TextMuted,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                        }
                    }
                }
            }
            view.errorText?.let { error ->
                item(key = "coding:error") { SubagentErrorBanner(view.status == SubagentStatus.INTERRUPTED, error) }
            }
            if (failed) item(key = "coding:retry") {
                Text("加载编码子会话失败，点击重试", color = Danger, modifier = Modifier.clickable { retry++ })
            }
            if (loading && events.isEmpty()) item(key = "coding:loading") {
                Row(
                    modifier = Modifier.padding(vertical = SpacingSm),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(SpacingSm),
                ) {
                    LoadingSpinner(modifier = Modifier.size(14.dp), color = Primary, strokeWidth = 1.6.dp)
                    Text("正在加载编码子会话…", style = MaterialTheme.typography.bodySmall, color = TextMuted)
                }
            }
            items(
                items = timelineRows,
                key = { it.key },
                contentType = { it.item.javaClass },
            ) { chatRow ->
                val item = chatRow.item
                val toggle = { expanded[item.key] = expanded[item.key] != true }
                when (item) {
                    is AgentTimelineItem.UserMessage -> UserEventMessage(
                        item.event, item.eventIndex, target, childId,
                        onImageOpen = onOpenGallery, onFileOpen = onOpenFile,
                    )
                    is AgentTimelineItem.ActivityGroup -> ActivityGroupItem(
                        nestedTodos = null, item = item, sessionId = childId, subagentSteps = emptyMap(),
                        sessionRunning = running, selectedSubagent = null, expandedSections = expanded,
                        onOpenSubagent = {},
                    )
                    is AgentTimelineItem.ThinkingGroup ->
                        ThinkingGroupItem(item, running, expanded[item.key] == true, toggle)
                    is AgentTimelineItem.AssistantMessage -> AssistantMessageItem(
                        item = item,
                        activeTarget = target,
                        sessionId = childId,
                        markdownRenderer = markdownRenderer,
                        imageDimensions = imageDimensions,
                        onAnswerImageOpen = { onOpenGallery(listOf(it), 0) },
                        onFileOpen = onOpenFile,
                        cache = markdownCache,
                        row = chatRow,
                    )
                    is AgentTimelineItem.Compaction ->
                        CompactionStatusItem(item, running, expanded[item.key] == true, toggle)
                }
            }
            if (running && events.none { it.partial }) item(key = "coding:typing") { TypingIndicator() }
            item(key = "coding:spacer") { Spacer(modifier = Modifier.height(SpacingMd)) }
        }
        if (running && !followBottom && !isAtBottom) {
            Row(
                modifier = Modifier
                    .align(Alignment.BottomEnd)
                    .navigationBarsPadding()
                    .padding(16.dp)
                    .clip(RoundedCornerShape(999.dp))
                    .background(Primary)
                    .clickable {
                        followBottom = true
                        scope.launch {
                            if (timelineRows.isNotEmpty()) listState.animateScrollToItem(timelineRows.size)
                        }
                    }
                    .padding(horizontal = 12.dp, vertical = 7.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Icon(Icons.Default.ArrowDownward, contentDescription = null, tint = Color.White, modifier = Modifier.size(14.dp))
                Text("回到底部", style = MaterialTheme.typography.labelSmall, color = Color.White)
            }
        }
    }
}
