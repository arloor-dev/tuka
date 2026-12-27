package com.arloor.tuka.feature.agent

import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.lazy.LazyListState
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
internal class ChatMarkdownCache(private val renderer: Markwon, timeline: LazyListState? = null) {
    val diagrams = MermaidCache(timeline)
    private val entries = object : android.util.LruCache<String, List<ChatBlock>>(256 * 1024) {
        override fun sizeOf(key: String, value: List<ChatBlock>) = 1024 + key.length + 128 * value.size
    }

    // An oversized reply must not evict the LRU, nor be reparsed for every group
    // of three blocks. Visible rows hold the list; release it once they leave.
    @Volatile private var oversized: Pair<String, WeakReference<List<ChatBlock>>>? = null

    // All vertical slices of one table must pan together. Keep scroll positions
    // independent of AST eviction, but never retain an unbounded number of them.
    private val tableScrolls = android.util.LruCache<String, ScrollState>(24)
    fun tableScroll(key: String): ScrollState = tableScrolls.get(key) ?: ScrollState(0).also { tableScrolls.put(key, it) }

    fun trim() {
        entries.evictAll()
        diagrams.evictAll()
        oversized = null
    }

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

// A blank line is only a safe checkpoint for independent top-level paragraphs.
// Leave lists, fences, tables, HTML and reference-bearing text to the full parser:
// later input can change their meaning. The completed event always parses normally.
internal class StreamingMarkdown(private val renderer: Markwon) {
    private var prefix = ""
    private val stable = mutableListOf<ChatBlock>()

    fun update(source: String): List<ChatBlock> {
        if (!source.startsWith(prefix)) {
            stable.clear()
            prefix = ""
        }
        var start = prefix.length
        while (true) {
            val end = source.indexOf("\n\n", start)
            if (end <= start) break
            val line = source.substring(start, end)
            if (line.any { it in "\n\r[<|" } || line.first().isWhitespace()) break
            // A single-line paragraph/heading cannot absorb a subsequent block
            // after a blank line. Test the AST rather than guessing list markers.
            val parsed = parseChatBlocks(line, renderer, streaming = true).singleOrNull() as? ChatBlock.Body ?: break
            val node = parsed.block.node
            if (node !is org.commonmark.node.Paragraph && node !is org.commonmark.node.Heading) break
            stable += parsed
            start = end + 2
        }
        if (start != prefix.length) prefix = source.substring(0, start)
        val tail = source.substring(start)
        if (stable.isEmpty()) return parseChatBlocks(source, renderer, streaming = true)
        return if (tail.isBlank()) stable.toList() else stable + parseChatBlocks(tail, renderer, streaming = true)
    }
}
