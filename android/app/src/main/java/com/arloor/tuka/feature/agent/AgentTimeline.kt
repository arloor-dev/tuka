package com.arloor.tuka.feature.agent

import com.arloor.tuka.core.agent.AgentCacheAnomaly
import com.arloor.tuka.core.agent.AgentCompatibilityNotice
import com.arloor.tuka.core.agent.AgentEvent
import com.arloor.tuka.core.agent.AgentPart
import com.arloor.tuka.core.agent.AgentUsage
import com.arloor.tuka.core.agent.agentHostedToolKind
import com.arloor.tuka.core.agent.agentHostedToolStatusFailed
import com.arloor.tuka.core.agent.agentHostedToolStatusLabel
import com.arloor.tuka.core.agent.agentHostedToolStatusTerminal
import com.arloor.tuka.core.agent.HostedToolKind
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.intOrNull

/**
 * 聊天时间线投影项：把连续的思考/工具调用轮次折叠成紧凑的活动组，
 * 不跨越用户消息或助手正文/图片/文件/错误，并展示本轮最后一次 LLM 调用的 Token 用量。
 */
internal sealed interface AgentTimelineItem {
    val key: String

    data class UserMessage(
        override val key: String,
        val eventIndex: Int,
        val event: AgentEvent,
    ) : AgentTimelineItem

    data class ActivityGroup(
        override val key: String,
        val firstEventIndex: Int,
        val steps: List<ActivityStep>,
        val isTailGroup: Boolean,
        val isInTailAssistantTurn: Boolean = isTailGroup,
        val trailingUsage: ReplyUsage? = null,
        val isFirstInAssistantTurn: Boolean,
        val todos: List<WorkCard> = emptyList(),
        val isLastActivity: Boolean = false,
    ) : AgentTimelineItem

    data class ThinkingGroup(
        override val key: String,
        val firstEventIndex: Int,
        val thoughts: List<ActivityStep.Thinking>,
        val isTailGroup: Boolean,
        val trailingUsage: ReplyUsage? = null,
        val isFirstInAssistantTurn: Boolean,
    ) : AgentTimelineItem

    data class AssistantMessage(
        override val key: String,
        val eventIndex: Int,
        val event: AgentEvent,
        val aggregatedUsage: ReplyUsage?,
        val isFirstInAssistantTurn: Boolean,
    ) : AgentTimelineItem

    data class Compaction(
        override val key: String,
        val eventIndex: Int,
        val event: AgentEvent,
        val part: AgentPart,
        val isTailItem: Boolean,
    ) : AgentTimelineItem
}

internal sealed interface ActivityStep {
    val key: String

    data class Thinking(
        override val key: String,
        val text: String?,
        val streaming: Boolean,
    ) : ActivityStep

    data class HostedTool(
        override val key: String,
        val part: AgentPart,
    ) : ActivityStep

    data class ToolCall(
        override val key: String,
        val execution: ToolExecution,
    ) : ActivityStep
}

internal data class ActivitySummary(
    val counts: List<Pair<String, Int>>,
    val thinkingCount: Int,
    val toolCallCount: Int,
    val stopped: Int,
    val activeTitle: String?,
) {
    val description: String
        get() {
            val parts = mutableListOf<String>()
            counts.forEach { (name, count) ->
                parts += "$name $count 次"
            }
            if (thinkingCount > 0) {
                parts += "思考 $thinkingCount 段"
            }
            return parts.joinToString(" · ")
        }
}

internal fun activityToolLabel(name: String?, execution: ToolExecution? = null): String = when (name?.trim()) {
    "mcp_search" -> if (execution != null && toolCallPreview(execution).isEmpty()) "查看 MCP 服务" else "搜索 MCP 工具"
    "mcp_call" -> "调用 MCP"
    "read_artifact" -> "读取工作产物"
    "write_artifact" -> "写入工作产物"
    "update_todos" -> "更新任务清单"
    "Read" -> "读取文件"
    "Write" -> "写入文件"
    "Edit" -> "编辑文件"
    "apply_patch" -> "应用补丁"
    "Grep", "Glob" -> "搜索文件"
    "shell", "bash", "bash_session" -> "执行命令"
    "await_task" -> "等待后台任务"
    "cancel_task" -> "停止后台任务"
    "task_output" -> "读取任务输出"
    "inspect_image" -> "查看图片"
    "load_skill" -> "加载技能"
    "browser_agent" -> "浏览器任务"
    "coding_agent" -> "编码任务"
    "computer_agent" -> "桌面任务"
    "ask_user" -> "询问用户"
    "web_search", "x_search" -> "搜索网页"
    "web_fetch" -> "读取网页"
    "code_interpreter" -> "执行代码"
    else -> name?.trim()?.takeIf { it.isNotEmpty() } ?: "工具调用"
}

private fun hostedToolActionLabel(name: String?): String = when (agentHostedToolKind(name)) {
    HostedToolKind.WebSearch -> "网页搜索"
    HostedToolKind.XSearch -> "X 搜索"
    HostedToolKind.ImageSearch -> "图片搜索"
    HostedToolKind.ImageUnderstanding -> "图片理解"
    HostedToolKind.XVideoUnderstanding -> "X 视频理解"
    HostedToolKind.FileSearch -> "文件搜索"
    HostedToolKind.CodeInterpreter -> "代码执行"
    HostedToolKind.ImageGeneration -> "图片生成"
    HostedToolKind.ComputerUse -> "电脑操作"
    HostedToolKind.Mcp -> "MCP 工具"
    HostedToolKind.Shell -> "命令执行"
    HostedToolKind.ApplyPatch -> "文件修改"
    HostedToolKind.Other -> name?.trim()?.takeIf { it.isNotEmpty() } ?: "托管工具"
}

private fun JsonElement?.asObject(): JsonObject? = this as? JsonObject

private fun JsonObject.stringField(key: String): String? {
    val primitive = this[key] as? JsonPrimitive ?: return null
    return if (primitive.isString) primitive.content else null
}

internal fun toolExecutionIsInterrupted(execution: ToolExecution): Boolean {
    val resObj = execution.result?.result.asObject() ?: return false
    when (resObj.stringField("stop_reason")?.lowercase()) {
        "cancelled", "user_steer", "human_takeover" -> return true
    }
    val errorCode = resObj.stringField("error_code")
    if (errorCode != null && errorCode.equals("cancelled", ignoreCase = true)) {
        return true
    }
    val err = resObj.stringField("error")?.trim()?.lowercase() ?: return false
    return err.startsWith("interrupted:")
}

internal fun toolExecutionOutcomeUnknown(execution: ToolExecution): Boolean {
    if (toolExecutionIsInterrupted(execution)) return false
    val name = execution.call?.name ?: execution.result?.name
    if (name != "mcp_call" && name != "mcp_search") return false
    return execution.result?.result.asObject()?.stringField("error_code") == "outcome_unknown"
}

internal fun toolExecutionHasWarnings(execution: ToolExecution): Boolean {
    val name = execution.call?.name ?: execution.result?.name
    if (name != "mcp_search") return false
    val warnings = execution.result?.result.asObject()?.get("warnings") as? JsonArray
    return warnings != null && warnings.isNotEmpty()
}

internal fun toolExecutionHasError(execution: ToolExecution): Boolean {
    if (toolExecutionIsInterrupted(execution)) return false
    val resObj = execution.result?.result.asObject() ?: return false
    if (resObj["error"] != null) return true
    val exitCode = (resObj["exit_code"] as? JsonPrimitive)?.intOrNull
    if (exitCode != null && exitCode != 0) return true
    val timedOut = (resObj["timed_out"] as? JsonPrimitive)?.booleanOrNull
    if (timedOut == true) return true
    return false
}

/** 去除常见 PowerShell UTF-8 编码样板前缀，让折叠态直接展示真实命令。 */
internal fun cleanShellPreview(raw: String): String {
    var s = raw.trim()
    val prefixes = listOf(
        "\$ErrorActionPreference='Stop';",
        "\$ErrorActionPreference = 'Stop';",
        "\$env:PYTHONUTF8=1;",
        "\$env:PYTHONUTF8 = 1;",
        "[Console]::OutputEncoding=[Text.UTF8Encoding]::new();",
        "[Console]::OutputEncoding = [Text.UTF8Encoding]::new();",
        "[Console]::InputEncoding=[Text.UTF8Encoding]::new();",
        "\$OutputEncoding=[Text.UTF8Encoding]::new();",
        "\$OutputEncoding = [Text.UTF8Encoding]::new();",
        "chcp 65001 > \$null;",
    )
    while (true) {
        val before = s
        for (prefix in prefixes) {
            if (s.startsWith(prefix)) {
                s = s.removePrefix(prefix).trimStart()
            }
        }
        if (s.startsWith("[Console]::OutputEncoding=") || s.startsWith("\$OutputEncoding=")) {
            val semi = s.indexOf(';')
            if (semi >= 0) {
                s = s.substring(semi + 1).trimStart()
            }
        }
        if (s == before) break
    }
    val firstLine = s.lineSequence()
        .map { it.trim() }
        .firstOrNull { it.isNotEmpty() && it != "@'" && it != "@\"" }
        ?: raw.trim()
    return firstLine.ifEmpty { raw.lineSequence().firstOrNull()?.trim().orEmpty() }
}

internal fun thinkingPreviewLine(text: String?, maxChars: Int = 56): String {
    if (text.isNullOrBlank()) return ""
    val firstLine = text.lineSequence()
        .map { it.trim().trimStart('#', '-', '>', ' ').trim('*', '_', '`', ' ') }
        .firstOrNull { it.isNotEmpty() }
        ?: return ""
    return if (firstLine.length <= maxChars) firstLine else firstLine.take(maxChars - 1) + "…"
}

internal fun toolCallPreview(execution: ToolExecution, maxChars: Int = 64): String {
    val argsObj = execution.call?.args.asObject()
    val resObj = execution.result?.result.asObject()
    val name = execution.call?.name ?: execution.result?.name
    if (name == "mcp_call" || name == "mcp_search") {
        val keys = if (name == "mcp_call") listOf("server", "name") else listOf("server", "query", "name")
        val values = keys.mapNotNull { argsObj?.stringField(it) ?: resObj?.stringField(it) }
            .filter { it.isNotBlank() }
        val parts = if (resObj?.stringField("error_code") == "outcome_unknown") {
            listOf("结果未知") + values
        } else {
            values
        }
        return parts.joinToString(" · ").replace(Regex("\\s+"), " ").trim().take(maxChars)
    }
    if (name == "await_task") {
        val ids = (argsObj?.get("task_ids") as? JsonArray)
            ?.mapNotNull { (it as? JsonPrimitive)?.takeIf { p -> p.isString }?.content?.trim()?.takeIf { s -> s.isNotEmpty() } }
            .orEmpty()
        val first = ids.firstOrNull()
        val parts = mutableListOf<String>()
        if (first != null) {
            val short = first.take(6)
            parts += if (ids.size > 1) "#$short 等 ${ids.size} 项" else "#$short"
        }
        when (argsObj?.stringField("wait_for")) {
            "all" -> parts += "全部完成"
            "any" -> parts += "任意完成"
        }
        val secs = (argsObj?.get("timeout_seconds") as? JsonPrimitive)?.intOrNull ?: 60
        parts += "超时 ${secs}s"
        if ((resObj?.get("timed_out") as? JsonPrimitive)?.booleanOrNull == true) {
            parts += "等待超时"
        }
        val joined = parts.joinToString(" · ")
        return if (joined.length <= maxChars) joined else joined.take(maxChars - 1) + "…"
    }
    if (name == "cancel_task") {
        val tid = argsObj?.stringField("task_id")?.trim().orEmpty()
            .ifEmpty { resObj?.stringField("task_id")?.trim().orEmpty() }
        return if (tid.isNotEmpty()) "#${tid.take(6)}" else ""
    }
    if (name == "task_output") {
        val tid = argsObj?.stringField("task_id")?.trim().orEmpty()
        val stream = argsObj?.stringField("stream")?.trim().orEmpty().ifEmpty { "stdout" }
        return if (tid.isNotEmpty()) "#${tid.take(6)} · $stream" else stream
    }
    if (name == "apply_patch") {
        val summary = quickApplyPatchPreview(argsObj?.stringField("patch").orEmpty())
        if (summary.isNotEmpty()) {
            return if (summary.length <= maxChars) summary else summary.take(maxChars - 1) + "…"
        }
    }
    if (name == "Edit") {
        val path = argsObj?.stringField("path").orEmpty().ifEmpty { argsObj?.stringField("file_path").orEmpty() }
        val summary = quickEditPreview(
            path = path,
            oldText = argsObj?.stringField("old_string").orEmpty(),
            newText = argsObj?.stringField("new_string").orEmpty(),
        )
        if (summary.isNotEmpty()) {
            return if (summary.length <= maxChars) summary else summary.take(maxChars - 1) + "…"
        }
    }
    if (name == "read_artifact") {
        return if (argsObj?.stringField("type")?.trim() == "walkthrough") "完工说明" else "实施方案"
    }
    if (argsObj == null) return ""
    if (execution.call?.name == "update_todos") {
        val todos = argsObj["todos"] as? JsonArray ?: return ""
        return "${todos.count { it.asObject()?.stringField("status") == "completed" }}/${todos.size}"
    }
    val keys = listOf("command", "cmd", "path", "file_path", "pattern", "query", "url", "task", "name")
    val target = keys.firstNotNullOfOrNull { key ->
        argsObj.stringField(key)?.trim()?.takeIf { it.isNotEmpty() }
    } ?: return ""
    val cleaned = cleanShellPreview(target)
        .lineSequence()
        .firstOrNull()
        ?.trim()
        .orEmpty()
    if (cleaned.length <= maxChars) return cleaned
    return cleaned.take(maxChars - 1) + "…"
}

internal fun summarizeActivity(steps: List<ActivityStep>, running: Boolean): ActivitySummary {
    val counts = LinkedHashMap<String, Int>()
    var thinkingCount = 0
    var toolCallCount = 0
    var stopped = 0
    var activeTitle: String? = null

    for (step in steps) {
        when (step) {
            is ActivityStep.Thinking -> {
                thinkingCount += 1
                if (running && step.streaming && activeTitle != "等待你的回复") {
                    activeTitle = "正在思考"
                }
            }
            is ActivityStep.ToolCall -> {
                toolCallCount += 1
                val toolName = step.execution.call?.name ?: step.execution.result?.name
                val label = activityToolLabel(toolName, step.execution)
                counts[label] = (counts[label] ?: 0) + 1
                val completed = step.execution.result != null
                if (toolExecutionIsInterrupted(step.execution) || (!completed && !running)) {
                    stopped += 1
                }
                if (!completed && running) {
                    if (toolName == "ask_user") {
                        activeTitle = "等待你的回复"
                    } else if (activeTitle != "等待你的回复") {
                        val preview = toolCallPreview(step.execution, maxChars = 48)
                        activeTitle = if (preview.isEmpty()) {
                            "正在$label"
                        } else {
                            "正在$label · $preview"
                        }
                    }
                }
            }
            is ActivityStep.HostedTool -> {
                toolCallCount += 1
                val label = hostedToolActionLabel(step.part.name)
                counts[label] = (counts[label] ?: 0) + 1
                val status = step.part.status?.trim()?.lowercase().orEmpty()
                val terminal = agentHostedToolStatusTerminal(step.part.status)
                if (!terminal && running && activeTitle != "等待你的回复") {
                    activeTitle = agentHostedToolStatusLabel(step.part.name, step.part.status)
                }
                if (agentHostedToolStatusFailed(step.part.status)) {
                    if (status == "cancelled" || status == "canceled") {
                        stopped += 1
                    }
                } else if (!terminal && !running) {
                    stopped += 1
                }
            }
        }
    }

    return ActivitySummary(
        counts = counts.entries.map { it.key to it.value },
        thinkingCount = thinkingCount,
        toolCallCount = toolCallCount,
        stopped = stopped,
        activeTitle = activeTitle,
    )
}

internal data class ReplyUsage(
    val reported: AgentUsage,
    val cacheHitInputTokens: Long,
    val cacheHitCachedTokens: Long,
    val cacheHitEstimated: Boolean,
    val cacheAnomalies: List<AgentCacheAnomaly> = emptyList(),
    val compatibilityNotices: List<AgentCompatibilityNotice> = emptyList(),
)

private fun mergeCacheAnomalies(
    existing: List<AgentCacheAnomaly>,
    incoming: List<AgentCacheAnomaly>,
): List<AgentCacheAnomaly> {
    if (incoming.isEmpty()) return existing
    val merged = existing.toMutableList()
    for (item in incoming) {
        if (item.code.isBlank() && item.summary.isBlank()) continue
        if (merged.none { it.code == item.code && it.summary == item.summary }) {
            merged += item
        }
    }
    return merged
}

private fun mergeCompatibilityNotices(
    existing: List<AgentCompatibilityNotice>,
    incoming: List<AgentCompatibilityNotice>,
): List<AgentCompatibilityNotice> {
    if (incoming.isEmpty()) return existing
    val merged = existing.toMutableList()
    for (item in incoming) {
        if (item.code.isBlank() && item.summary.isBlank()) continue
        if (merged.none { it.code == item.code && it.summary == item.summary }) {
            merged += item
        }
    }
    return merged
}

internal fun replyUsageFor(usage: AgentUsage?, hasHostedTool: Boolean = false): ReplyUsage? {
    if (usage == null) return null
    val anomalies = mergeCacheAnomalies(emptyList(), usage.cacheAnomalies)
    val notices = mergeCompatibilityNotices(emptyList(), usage.compatibilityNotices)
    if (usage.inputTokens <= 0 && usage.outputTokens <= 0 && usage.thinkingTokens <= 0 &&
        usage.cachedTokens <= 0 && usage.totalTokens <= 0 && usage.estimatedInputTokens <= 0 &&
        usage.providerWindowTokens <= 0 && anomalies.isEmpty() && notices.isEmpty()
    ) return null
    val estimated = hasHostedTool && usage.estimatedInputTokens > 0
    val input = if (estimated) usage.estimatedInputTokens else usage.inputTokens
    val cached = if (estimated) minOf(usage.cachedTokens, input) else usage.cachedTokens
    return ReplyUsage(
        reported = usage,
        cacheHitInputTokens = input.toLong(),
        cacheHitCachedTokens = cached.toLong(),
        cacheHitEstimated = estimated,
        cacheAnomalies = anomalies,
        compatibilityNotices = notices,
    )
}

private fun eventHasBody(event: AgentEvent): Boolean {
    if (event.error != null) return true
    if (event.partial && event.parts.isEmpty()) return true
    return event.parts.any { part ->
        (part.isText && !part.text.isNullOrBlank()) || part.isImage || part.isFile
    }
}

internal fun buildAgentTimeline(
    events: List<AgentEvent>,
    toolExecutions: ToolExecutionIndex,
    running: Boolean,
    startIndex: Int = 0,
): List<AgentTimelineItem> {
    val items = mutableListOf<AgentTimelineItem>()
    val pendingSteps = mutableListOf<ActivityStep>()
    var pendingFirstEventIndex: Int? = null
    var pendingAnchorKey: String? = null
    var seenAssistantItemInTurn = false
    var groupUsage: ReplyUsage? = null
    val lastUserIndex = events.indexOfLast { it.isUser }

    fun flushPending(isTailGroup: Boolean, trailingUsage: ReplyUsage? = null) {
        if (pendingSteps.isEmpty()) return
        val firstIndex = pendingFirstEventIndex ?: 0
        val anchor = pendingAnchorKey ?: "idx-$firstIndex"
        val stepsSnapshot = pendingSteps.toList()
        val hasTools = stepsSnapshot.any { it is ActivityStep.ToolCall || it is ActivityStep.HostedTool }
        val isFirst = !seenAssistantItemInTurn
        val inTailAssistantTurn = firstIndex > lastUserIndex
        seenAssistantItemInTurn = true
        if (hasTools) {
            items += AgentTimelineItem.ActivityGroup(
                key = "activity:$anchor",
                firstEventIndex = firstIndex,
                steps = stepsSnapshot,
                isTailGroup = isTailGroup,
                isInTailAssistantTurn = inTailAssistantTurn,
                trailingUsage = trailingUsage,
                isFirstInAssistantTurn = isFirst,
            )
        } else {
            val thoughts = stepsSnapshot.filterIsInstance<ActivityStep.Thinking>()
            if (thoughts.isNotEmpty()) {
                items += AgentTimelineItem.ThinkingGroup(
                    key = "thinking:$anchor",
                    firstEventIndex = firstIndex,
                    thoughts = thoughts,
                    isTailGroup = isTailGroup,
                    trailingUsage = trailingUsage,
                    isFirstInAssistantTurn = isFirst,
                )
            }
        }
        pendingSteps.clear()
        pendingFirstEventIndex = null
        pendingAnchorKey = null
    }

    for (eventIndex in startIndex until events.size) {
        val event = events[eventIndex]
        if (event.isUser) {
            // 理论上上一组助手消息已在 groupEnd 处刷新，这里做防御性兜底。
            flushPending(isTailGroup = false)
            items += AgentTimelineItem.UserMessage(
                key = "user:${event.stableId}",
                eventIndex = eventIndex,
                event = event,
            )
            seenAssistantItemInTurn = false
            groupUsage = null
            continue
        }

        val compactionPart = event.parts.firstOrNull { it.isCompaction }
        if (compactionPart != null) {
            flushPending(isTailGroup = false)
            val isTailOfConversation = eventIndex == events.lastIndex
            val isGroupEnd = isTailOfConversation || events[eventIndex + 1].isUser
            if (isGroupEnd && (!isTailOfConversation || !running) && !event.partial && groupUsage != null) {
                val lastItem = items.lastOrNull()
                if (lastItem is AgentTimelineItem.AssistantMessage && lastItem.aggregatedUsage == null) {
                    items[items.lastIndex] = lastItem.copy(aggregatedUsage = groupUsage)
                } else if (lastItem is AgentTimelineItem.ActivityGroup && lastItem.trailingUsage == null) {
                    items[items.lastIndex] = lastItem.copy(trailingUsage = groupUsage)
                }
            }
            items += AgentTimelineItem.Compaction(
                key = "compaction:${event.stableId}",
                eventIndex = eventIndex,
                event = event,
                part = compactionPart,
                isTailItem = isTailOfConversation,
            )
            continue
        }

        if (!event.partial) {
            replyUsageFor(event.usage, event.parts.any { it.isHostedToolStatus })?.let { latest ->
                val mergedAnomalies = mergeCacheAnomalies(
                    groupUsage?.cacheAnomalies.orEmpty(),
                    latest.cacheAnomalies,
                )
                val mergedNotices = mergeCompatibilityNotices(
                    groupUsage?.compatibilityNotices.orEmpty(),
                    latest.compatibilityNotices,
                )
                groupUsage = latest.copy(
                    cacheAnomalies = mergedAnomalies,
                    compatibilityNotices = mergedNotices,
                )
            }
        }

        // 收集当前事件的思考、托管工具和工具调用步骤
        val eventSteps = mutableListOf<ActivityStep>()
        event.parts.forEachIndexed { partIndex, part ->
            val location = ToolPartLocation(eventIndex, partIndex)
            when {
                part.isThinking -> {
                    if (event.partial || !part.text.isNullOrBlank()) {
                        eventSteps += ActivityStep.Thinking(
                            key = "${event.stableId}:thinking:$partIndex",
                            text = part.text,
                            streaming = event.partial,
                        )
                    }
                }
                part.isHostedToolStatus -> {
                    eventSteps += ActivityStep.HostedTool(
                        key = "${event.stableId}:hosted:${part.name ?: partIndex}:$partIndex",
                        part = part,
                    )
                }
                part.isToolCall -> {
                    toolExecutions.byCallLocation[location]?.let { exec ->
                        eventSteps += ActivityStep.ToolCall(
                            key = "${event.stableId}:tool:${exec.call?.callId ?: partIndex}:$partIndex",
                            execution = exec,
                        )
                    }
                }
                part.isToolResult && location !in toolExecutions.matchedResultLocations -> {
                    toolExecutions.unmatchedResults[location]?.let { exec ->
                        eventSteps += ActivityStep.ToolCall(
                            key = "${event.stableId}:result:${exec.result?.callId ?: partIndex}:$partIndex",
                            execution = exec,
                        )
                    }
                }
            }
        }

        if (eventSteps.isNotEmpty()) {
            if (pendingFirstEventIndex == null) {
                pendingFirstEventIndex = eventIndex
                pendingAnchorKey = event.stableId
            }
            pendingSteps += eventSteps
        }

        val isGroupEnd = eventIndex == events.lastIndex || events[eventIndex + 1].isUser
        val isTailOfConversation = eventIndex == events.lastIndex
        val hasBody = eventHasBody(event)

        if (hasBody) {
            flushPending(isTailGroup = false)
            val showGroupUsage = isGroupEnd && (!isTailOfConversation || !running) && !event.partial
            val isFirst = !seenAssistantItemInTurn
            seenAssistantItemInTurn = true
            items += AgentTimelineItem.AssistantMessage(
                key = "msg:${event.stableId}",
                eventIndex = eventIndex,
                event = event,
                aggregatedUsage = if (showGroupUsage) groupUsage else null,
                isFirstInAssistantTurn = isFirst,
            )
        } else if (isGroupEnd) {
            val showTrailingUsage = (!isTailOfConversation || !running) && !event.partial
            if (pendingSteps.isNotEmpty()) {
                flushPending(
                    isTailGroup = isTailOfConversation,
                    trailingUsage = if (showTrailingUsage) groupUsage else null,
                )
            } else if (showTrailingUsage && groupUsage != null) {
                // 如果整轮最后一条可见项是前面的 AssistantMessage，把末次调用用量补挂到它身上，避免额外空行。
                val lastItem = items.lastOrNull()
                if (lastItem is AgentTimelineItem.AssistantMessage && lastItem.aggregatedUsage == null) {
                    items[items.lastIndex] = lastItem.copy(aggregatedUsage = groupUsage)
                } else if (lastItem is AgentTimelineItem.ActivityGroup && lastItem.trailingUsage == null) {
                    items[items.lastIndex] = lastItem.copy(trailingUsage = groupUsage)
                }
            }
        }
    }

    // The incremental projection always starts at a user boundary. Tool calls
    // already carry their absolute locations; no per-event reply-start array needed.
    var replyStart = startIndex
    val lastActivity = items.indexOfLast { it is AgentTimelineItem.ActivityGroup }
    val currentTodos = linkedMapOf<String, WorkCard>()
    items.forEachIndexed { itemIndex, item ->
        when (item) {
            is AgentTimelineItem.UserMessage -> {
                replyStart = item.eventIndex + 1
                currentTodos.clear()
            }
            is AgentTimelineItem.ActivityGroup -> {
                item.steps.forEach { step ->
                    if (step is ActivityStep.ToolCall) {
                        todoCardFromExecution(step.execution, replyStart)?.let { card ->
                            currentTodos[card.workId] = card
                        }
                    }
                }
                items[itemIndex] = item.copy(
                    todos = currentTodos.values.toList(),
                    isLastActivity = itemIndex == lastActivity,
                )
            }
            else -> Unit
        }
    }

    return items
}

internal fun formatCompactionDetail(part: AgentPart): String? {
    val obj = part.result.asObject() ?: return null
    val before = (obj["budgetBefore"] as? JsonPrimitive)?.intOrNull?.takeIf { it > 0 }
    val after = (obj["budgetAfter"] as? JsonPrimitive)?.intOrNull?.takeIf { it > 0 }
    val eventCount = (obj["eventCount"] as? JsonPrimitive)?.intOrNull?.takeIf { it > 0 }
    fun formatCount(value: Int): String = when {
        value >= 1_000_000 -> "%.2f".format(value / 1_000_000.0).trimEnd('0').trimEnd('.') + "M"
        value >= 1_000 -> "%.1f".format(value / 1_000.0).removeSuffix(".0") + "k"
        else -> value.toString()
    }
    return when {
        before != null && after != null -> "${formatCount(before)} → ${formatCount(after)}"
        before != null -> "预计 ${formatCount(before)}"
        eventCount != null -> "$eventCount 条历史"
        else -> null
    }
}

internal fun compactionTrigger(part: AgentPart): String =
    part.result.asObject()?.stringField("trigger")?.trim()?.lowercase().orEmpty()

internal fun isIdleCompaction(part: AgentPart): Boolean =
    compactionTrigger(part) == "idle"

internal fun isManualCompaction(part: AgentPart): Boolean =
    compactionTrigger(part) == "manual"

internal fun hasCompactableHistory(events: List<AgentEvent>): Boolean {
    for (i in events.lastIndex downTo 0) {
        val event = events[i]
        if (event.partial) continue
        val compactionParts = event.parts.filter { it.type == "compaction" }
        if (compactionParts.isNotEmpty() && compactionParts.size == event.parts.size) {
            val completed = compactionParts.any { part ->
                val status = part.status?.trim()?.lowercase().orEmpty().ifEmpty { "completed" }
                status == "completed"
            }
            if (completed) return false
            continue
        }
        if (event.parts.any { it.type != "compaction" }) {
            return true
        }
    }
    return false
}
