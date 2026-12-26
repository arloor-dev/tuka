package com.arloor.tuka.feature.agent

import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import com.arloor.tuka.core.agent.AgentEvent
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext

internal data class ChatRow(
    val item: AgentTimelineItem,
    val blocks: IntRange? = null,
    val last: Boolean = true,
) {
    val continuation = blocks != null && blocks.first != 0
    val key = if (blocks != null && blocks.first != 0) "block:${blocks.first}:${item.key}" else item.key
}

// Completed server events are normalized to one text part. Preserve the old path
// for multipart exceptions, streaming text, and short replies.
private fun AgentEvent.longBody(): String? {
    if (isUser || partial) return null
    val body = parts.firstOrNull { it.isText }?.text ?: return null
    if (body.length < 1200 && body.count { it == '\n' } < 16) return null
    return body.takeIf { parts.count { it.isText } == 1 && '\n' in it }
}

internal fun chatRows(items: List<AgentTimelineItem>, counts: Map<String, Int>): List<ChatRow> = buildList {
    for (item in items) {
        val count = if (counts.isEmpty()) 0 else
            (item as? AgentTimelineItem.AssistantMessage)?.event?.longBody()?.let(counts::get) ?: 0
        if (count <= 4) {
            add(ChatRow(item))
        } else {
            for (start in 0 until count step 3) {
                val end = minOf(start + 3, count)
                add(ChatRow(item, start until end, last = end == count))
            }
        }
    }
}

@Composable
internal fun rememberChatBlockCounts(
    stableEvents: List<AgentEvent>,
    cache: ChatMarkdownCache,
): Map<String, Int>? {
    // Only keep counts outside the bounded block cache. Parsing never renders spans
    // or touches a View. Reuse counts on append, discard removed/edited bodies.
    var counts by remember(cache) { mutableStateOf<Map<String, Int>?>(null) }
    LaunchedEffect(cache, stableEvents) {
        val previous = counts.orEmpty()
        counts = withContext(Dispatchers.Default) {
            val next = mutableMapOf<String, Int>()
            for (event in stableEvents) {
                ensureActive()
                val body = event.longBody() ?: continue
                next.getOrPut(body) { previous[body] ?: cache.blocks(body).size }
            }
            next
        }
    }
    return counts
}

@Composable
internal fun rememberChatRows(
    events: List<AgentEvent>,
    stableEvents: List<AgentEvent>,
    tools: ToolExecutionIndex,
    running: Boolean,
    counts: Map<String, Int>,
): List<ChatRow> {
    val streaming = events.size > stableEvents.size
    val start = remember(stableEvents, streaming) {
        if (streaming) stableEvents.indexOfLast { it.isUser }.coerceAtLeast(0) else events.size
    }
    val history = remember(stableEvents, tools, running, streaming) {
        if (start == 0) emptyList() else if (!streaming) buildAgentTimeline(stableEvents, tools, running)
        else {
            // Include the next question as a sentinel to finalize the preceding
            // turn's usage, compaction and activity flags exactly like a full build.
            buildAgentTimeline(stableEvents.subList(0, start + 1), tools, running).dropLast(1)
        }
    }
    val tail = remember(events, tools, running, start) {
        if (streaming) buildAgentTimeline(events, tools, running, start) else emptyList()
    }
    val tailHasActivity = tail.any { it is AgentTimelineItem.ActivityGroup }
    val prefix = remember(history, counts, tailHasActivity) {
        val finalized = if (!tailHasActivity) history else history.map {
            if (it is AgentTimelineItem.ActivityGroup && it.isLastActivity) it.copy(isLastActivity = false) else it
        }
        chatRows(finalized, counts)
    }
    return remember(prefix, tail, counts) {
        if (tail.isEmpty()) prefix else {
            val suffix = chatRows(tail, counts)
            object : AbstractList<ChatRow>() {
                override val size = prefix.size + suffix.size
                override fun get(index: Int) = if (index < prefix.size) prefix[index] else suffix[index - prefix.size]
            }
        }
    }
}
