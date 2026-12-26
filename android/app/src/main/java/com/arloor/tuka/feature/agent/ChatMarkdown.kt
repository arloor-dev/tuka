package com.arloor.tuka.feature.agent

import io.noties.markwon.Markwon
import java.lang.ref.WeakReference

// One independently renderable top-level block. Keep tables, fenced code and lists
// intact; in particular, never split raw Markdown at arbitrary blank lines.
internal sealed interface ChatBlock {
    data class Body(val block: MarkdownNodeBlock) : ChatBlock
    data class Table(val table: MarkdownTable) : ChatBlock
    data class Fallback(val source: String) : ChatBlock
}

internal fun parseChatBlocks(markdown: String, renderer: Markwon, streaming: Boolean): List<ChatBlock> = buildList {
    for (segment in splitMarkdownSegments(markdown, streaming)) {
        when (segment) {
            is MarkdownSegment.Table -> add(ChatBlock.Table(segment.table))
            is MarkdownSegment.Text -> {
                val document = renderer.parse(normalizeMarkdownImageDestinations(segment.markdown))
                val blocks = markdownNodeBlocks(document)
                if (blocks.isEmpty()) add(ChatBlock.Fallback(segment.markdown))
                blocks.forEach { add(ChatBlock.Body(it)) }
            }
        }
    }
}

// Scoped to a single chat and renderer. Only cache completed, detached blocks after
// image extraction. Never share TextViews, Spannables or partially parsed documents.
internal class ChatMarkdownCache(private val renderer: Markwon) {
    private val entries = object : android.util.LruCache<String, List<ChatBlock>>(256 * 1024) {
        override fun sizeOf(key: String, value: List<ChatBlock>) = 1024 + key.length + 128 * value.size
    }

    // An oversized reply must not evict the LRU, nor be reparsed for every group
    // of three blocks. Visible rows hold the list; release it once they leave.
    @Volatile private var oversized: Pair<String, WeakReference<List<ChatBlock>>>? = null

    fun blocks(markdown: String): List<ChatBlock> {
        entries.get(markdown)?.let { return it }
        oversized?.takeIf { it.first == markdown }?.second?.get()?.let { return it }
        val blocks = parseChatBlocks(markdown, renderer, streaming = false)
        if (markdown.length <= 64 * 1024 && blocks.size <= 512) {
            entries.put(markdown, blocks)
        } else {
            oversized = markdown to WeakReference(blocks)
        }
        return blocks
    }
}

// Only literal cells bypass Markwon. Keep escapes, entities, URLs, lists and other
// potential markup on the rich path even if this occasionally costs a false positive.
internal fun isLiteralCell(text: String): Boolean {
    if (text.startsWith("- ") || text.startsWith("+ ") || text.startsWith("---")) return false
    if (text.firstOrNull()?.isDigit() == true && orderedMarker.containsMatchIn(text)) return false
    return text.none { it in "`*_~[]<>\\&#|\n\r" }
}

private val orderedMarker = Regex("^\\d{1,9}[.)](?:\\s|$)")
