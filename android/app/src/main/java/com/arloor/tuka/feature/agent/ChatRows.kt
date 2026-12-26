package com.arloor.tuka.feature.agent

import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import com.arloor.tuka.core.agent.AgentEvent
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext

private const val TABLE_SLICE_SIZE = 24

internal data class ChatSlice(val blocks: IntRange, val tableRows: IntRange? = null)
internal data class IndexedReply(val event: AgentEvent, val slices: List<ChatSlice>)

internal data class ChatRow(
    val item: AgentTimelineItem,
    val slice: ChatSlice? = null,
    val last: Boolean = true,
) {
    val blocks get() = slice?.blocks
    val insideTable = (slice?.tableRows?.first ?: 0) > 0
    val continuation = insideTable || (slice?.blocks?.first ?: 0) > 0
    val key = when {
        insideTable -> "table:${slice!!.blocks.first}:${slice.tableRows!!.first}:${item.key}"
        continuation -> "block:${slice!!.blocks.first}:${item.key}"
        else -> item.key
    }
    val eventIndex get() = when (item) {
        is AgentTimelineItem.UserMessage -> item.eventIndex
        is AgentTimelineItem.AssistantMessage -> item.eventIndex
        is AgentTimelineItem.Compaction -> item.eventIndex
        is AgentTimelineItem.ActivityGroup -> item.firstEventIndex
        is AgentTimelineItem.ThinkingGroup -> item.firstEventIndex
    }
}

// Never cut raw source: a fence, reference definition or list may span paragraphs.
internal fun chatSlices(blocks: List<ChatBlock>): List<ChatSlice> = buildList {
    var start = 0
    fun flush(end: Int) {
        while (start < end) {
            val next = minOf(start + 3, end)
            add(ChatSlice(start until next))
            start = next
        }
    }
    blocks.forEachIndexed { index, block ->
        if (block is ChatBlock.Table && block.table.rows.size >= 2 * TABLE_SLICE_SIZE) {
            flush(index)
            val size = block.table.rows.size
            for (row in 0 until size step TABLE_SLICE_SIZE) {
                add(ChatSlice(index..index, row until minOf(row + TABLE_SLICE_SIZE, size)))
            }
            start = index + 1
        }
    }
    if (isNotEmpty() || blocks.size > 4) flush(blocks.size)
}

internal fun chatRows(items: List<AgentTimelineItem>, layouts: Map<Int, IndexedReply>): List<ChatRow> = buildList {
    for (item in items) {
        val slices = if (item is AgentTimelineItem.AssistantMessage) {
            layouts[item.eventIndex]?.takeIf { it.event == item.event }?.slices
        } else null
        if (slices.isNullOrEmpty()) add(ChatRow(item))
        else slices.forEachIndexed { i, slice -> add(ChatRow(item, slice, last = i == slices.lastIndex)) }
    }
}

// Keep only layout metadata for visited replies. Parsing and the bounded AST cache
// are limited to a moving neighbourhood, not the full conversation on every open.
internal class ChatWindow {
    var layouts by mutableStateOf(emptyMap<Int, IndexedReply>())
    var ready by mutableStateOf(false)

    suspend fun index(events: List<AgentEvent>, center: Int, cache: ChatMarkdownCache) {
        val previous = layouts
        val window = maxOf(0, center - 8)..minOf(events.lastIndex, center + 8)
        val additions = withContext(Dispatchers.Default) {
            buildMap {
                for (i in window) {
                    ensureActive()
                    val event = events[i]
                    if (event.isUser || event.partial || previous[i]?.event == event) continue
                    val body = event.parts.firstOrNull { it.isText }?.text ?: continue
                    if (body.length < 1200 && body.count { it == '\n' } < 16) continue
                    if ('\n' !in body || event.parts.count { it.isText } != 1) continue
                    put(i, IndexedReply(event, chatSlices(cache.blocks(body))))
                }
            }
        }
        if (additions.isNotEmpty()) layouts = previous + additions
        ready = true
    }
}

@Composable
internal fun IndexVisibleReplies(
    window: ChatWindow,
    events: List<AgentEvent>,
    rows: List<ChatRow>,
    state: LazyListState,
    cache: ChatMarkdownCache,
    initialEvent: Int,
    restored: Boolean,
) {
    val currentRows by rememberUpdatedState(rows)
    LaunchedEffect(window, events) {
        if (events.isEmpty()) return@LaunchedEffect
        if (!window.ready) window.index(events, initialEvent, cache)
        else window.layouts = window.layouts.filter { (i, reply) -> events.getOrNull(i) == reply.event }
    }
    // Wait for the requested anchor to be measured. The transient first row
    // before restoration must not trigger a second batch of leading inserts.
    LaunchedEffect(window, events, restored) {
        if (!restored || events.isEmpty()) return@LaunchedEffect
        androidx.compose.runtime.withFrameNanos { }
        snapshotFlow {
            val first = state.firstVisibleItemIndex
            val key = state.layoutInfo.visibleItemsInfo.firstOrNull { it.index == first }?.key
            currentRows.getOrNull(first)?.takeIf { it.key == key }?.eventIndex?.div(4)
        }.collect { group ->
            if (group != null) window.index(events, group * 4 + 2, cache)
        }
    }
}

@Composable
internal fun rememberChatRows(
    events: List<AgentEvent>,
    stableEvents: List<AgentEvent>,
    tools: ToolExecutionIndex,
    running: Boolean,
    layouts: Map<Int, IndexedReply>,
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
    val prefix = remember(history, layouts, tailHasActivity) {
        val finalized = if (!tailHasActivity) history else history.map {
            if (it is AgentTimelineItem.ActivityGroup && it.isLastActivity) it.copy(isLastActivity = false) else it
        }
        chatRows(finalized, layouts)
    }
    return remember(prefix, tail, layouts) {
        if (tail.isEmpty()) prefix else {
            val suffix = chatRows(tail, layouts)
            object : AbstractList<ChatRow>() {
                override val size = prefix.size + suffix.size
                override fun get(index: Int) = if (index < prefix.size) prefix[index] else suffix[index - prefix.size]
            }
        }
    }
}
