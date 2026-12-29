package com.arloor.tuka.feature.agent

import com.arloor.tuka.core.agent.AgentEvent
import com.arloor.tuka.core.agent.ChatSession
import com.arloor.tuka.core.agent.SessionDetailResponse
import com.arloor.tuka.core.agent.SessionListResponse
import com.arloor.tuka.core.agent.SideChatListItem

private val titleSpaces = Regex("[\\s\\p{Z}\\u0085]+")

// The shared submission receipt has no title. Match the daemon's 28-code-point preview.
internal fun AgentEvent.openingTitle(): String {
    val preview = text.replace(titleSpaces, " ").trim()
    if (preview.isEmpty()) return when {
        parts.any { it.isFile } -> "文件分析"
        parts.any { it.isImage } -> "图片分析"
        else -> EMPTY_SESSION_TITLE
    }
    return if (preview.codePointCount(0, preview.length) <= 28) preview
    else preview.substring(0, preview.offsetByCodePoints(0, 27)) + "…"
}

// Main-thread only. A rename doesn't advance the run revision or the activity time.
// Overlay only notifications received during each read; a later read is authoritative
// again (including after an SSE disconnect). No serialization or long-lived title cache.
internal class SessionTitleReads {
    private val pending = mutableSetOf<Changes>()

    fun updated(id: String, title: String) {
        pending.forEach { it.titles[id] = title }
    }

    suspend fun <T> read(block: suspend Changes.() -> T): T {
        val changes = Changes()
        pending.add(changes)
        return try {
            changes.block()
        } finally {
            pending.remove(changes)
        }
    }

    class Changes {
        val titles = mutableMapOf<String, String>()

        private fun merge(session: ChatSession) =
            titles[session.id]?.let { session.copy(title = it) } ?: session

        fun detail(value: SessionDetailResponse) =
            if (titles.isEmpty()) value else value.copy(session = value.session?.let(::merge))

        fun page(value: SessionListResponse) =
            if (titles.isEmpty()) value else value.copy(sessions = value.sessions.map(::merge))

        fun sides(value: List<SideChatListItem>) = if (titles.isEmpty()) value else value.map { side ->
            titles[side.id]?.let { side.copy(title = it) } ?: side
        }
    }
}
