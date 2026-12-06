package com.anonymous.stocknative.nativeapp.feature.agent

import org.commonmark.node.BlockQuote
import org.commonmark.node.BulletList
import org.commonmark.node.Code
import org.commonmark.node.Delimited
import org.commonmark.node.FencedCodeBlock
import org.commonmark.node.HardLineBreak
import org.commonmark.node.Heading
import org.commonmark.node.HtmlBlock
import org.commonmark.node.HtmlInline
import org.commonmark.node.Image
import org.commonmark.node.IndentedCodeBlock
import org.commonmark.node.Link
import org.commonmark.node.LinkReferenceDefinition
import org.commonmark.node.ListBlock
import org.commonmark.node.ListItem
import org.commonmark.node.Node
import org.commonmark.node.OrderedList
import org.commonmark.node.Paragraph
import org.commonmark.node.SoftLineBreak
import org.commonmark.node.Text

internal data class MarkdownNodeBlock(
    val node: Node,
    val fingerprint: Long,
    /** Images lifted out of [node]; the TextView cannot load them, Compose renders them below. */
    val images: List<MarkdownImage> = emptyList(),
    val hasText: Boolean = true,
)

internal data class MarkdownImage(
    val source: String,
    val alt: String,
)

internal data class MarkdownCodeBlock(
    val code: String,
    val language: String,
)

internal data class MarkdownMermaidBlock(
    val source: String,
)

internal fun MarkdownNodeBlock.mermaidBlockOrNull(
    streaming: Boolean = false,
): MarkdownMermaidBlock? {
    if (streaming) return null
    val fenced = node as? FencedCodeBlock ?: return null
    val language = fenced.info
        ?.trim()
        ?.substringBefore(' ')
        ?.lowercase()
        ?: return null
    if (language != "mermaid") return null
    return MarkdownMermaidBlock(source = fenced.literal.removeSuffix("\n"))
}

internal fun MarkdownNodeBlock.codeBlockOrNull(): MarkdownCodeBlock? = when (node) {
    is FencedCodeBlock -> MarkdownCodeBlock(
        code = node.literal.removeSuffix("\n"),
        language = node.info
            ?.trim()
            ?.substringBefore(' ')
            ?.takeIf(String::isNotBlank)
            ?: "code",
    )
    is IndentedCodeBlock -> MarkdownCodeBlock(
        code = node.literal.removeSuffix("\n"),
        language = "code",
    )
    else -> null
}

/** Returns independently renderable top-level CommonMark blocks in document order. */
internal fun markdownNodeBlocks(document: Node): List<MarkdownNodeBlock> = buildList {
    var node = document.firstChild
    while (node != null) {
        val next = node.next
        // Render each block in isolation. Markwon otherwise observes the original next sibling
        // and appends inter-block newlines inside the TextView, defeating stable Compose spacing.
        node.unlink()
        if (node !is LinkReferenceDefinition) {
            val fingerprint = markdownNodeFingerprint(node)
            val liftedImages = liftImages(node)
            val images = if (node !is FencedCodeBlock && node !is IndentedCodeBlock) {
                mergeInlineSubagentScreenshots(node, liftedImages)
            } else {
                liftedImages
            }
            add(
                MarkdownNodeBlock(
                    node = node,
                    fingerprint = fingerprint,
                    images = images,
                    hasText = liftedImages.isEmpty() || hasRenderableContent(node),
                ),
            )
        }
        node = next
    }
}

private fun liftImages(root: Node): List<MarkdownImage> {
    val found = mutableListOf<Image>()
    fun collect(node: Node) {
        if (node is Image) {
            found += node
            return
        }
        var child = node.firstChild
        while (child != null) {
            collect(child)
            child = child.next
        }
    }
    collect(root)
    return found.map { image ->
        val alt = buildString { appendPlainText(image) }.trim()
        val parent = image.parent
        // Drop the line break that only separated the image from adjacent text.
        val previous = image.previous
        val next = image.next
        if (previous is SoftLineBreak || previous is HardLineBreak) {
            previous.unlink()
        } else if (previous == null && (next is SoftLineBreak || next is HardLineBreak)) {
            next.unlink()
        }
        image.unlink()
        if (parent is Link && parent.firstChild == null) parent.unlink()
        MarkdownImage(source = image.destination.orEmpty(), alt = alt)
    }
}

private fun StringBuilder.appendPlainText(node: Node) {
    var child = node.firstChild
    while (child != null) {
        when (child) {
            is Text -> append(child.literal)
            is Code -> append(child.literal)
            else -> appendPlainText(child)
        }
        child = child.next
    }
}

private fun StringBuilder.appendBlockPlainText(node: Node) {
    var child = node.firstChild
    while (child != null) {
        when (child) {
            is Text -> append(child.literal)
            is Code -> {
                append(' ')
                append(child.literal)
                append(' ')
            }
            is Paragraph, is ListItem, is Heading -> {
                if (isNotEmpty()) append('\n')
                appendBlockPlainText(child)
                append('\n')
            }
            else -> appendBlockPlainText(child)
        }
        child = child.next
    }
}

/**
 * 兜底识别回复文本或行内代码中明确引用的浏览器/桌面子代理截图路径（如 browser-runs/.../screenshots/shot-4.png），
 * 若未通过 Markdown 图片语法嵌入，则附加为可预览图片展示，并按规范化路径去重。
 */
private fun mergeInlineSubagentScreenshots(
    root: Node,
    lifted: List<MarkdownImage>,
): List<MarkdownImage> {
    val plain = buildString { appendBlockPlainText(root) }
    val detected = extractSubagentScreenshotPathsFromText(plain)
    if (detected.isEmpty()) return lifted
    val existingKeys = lifted.mapTo(mutableSetOf()) { normalizeScreenshotPathKey(it.source) }
    val extra = mutableListOf<MarkdownImage>()
    detected.forEach { path ->
        val key = normalizeScreenshotPathKey(path)
        if (existingKeys.add(key)) {
            val fileName = path.replace('\\', '/').substringAfterLast('/').ifBlank { "截图" }
            extra += MarkdownImage(source = path, alt = fileName)
        }
    }
    return if (extra.isEmpty()) lifted else lifted + extra
}

private fun hasRenderableContent(node: Node): Boolean {
    if (node.firstChild == null) {
        return when (node) {
            is Text -> node.literal.isNotBlank()
            is SoftLineBreak, is HardLineBreak -> false
            is Paragraph, is Heading, is Link, is Delimited, is BlockQuote, is ListBlock, is ListItem -> false
            else -> true
        }
    }
    var child = node.firstChild
    while (child != null) {
        if (hasRenderableContent(child)) return true
        child = child.next
    }
    return false
}

/**
 * Computes a stable structural fingerprint without rendering the node. When streaming appends
 * content only the changing block receives a new fingerprint; completed blocks retain their
 * remembered rendered text and TextView instance.
 */
internal fun markdownNodeFingerprint(root: Node): Long {
    var hash = HASH_SEED

    fun mix(value: Int) {
        hash = (hash xor value.toLong()) * HASH_MULTIPLIER
    }

    fun mix(value: String?) {
        if (value == null) {
            mix(NULL_MARKER)
            return
        }
        mix(value.length)
        value.forEach { mix(it.code) }
        mix(STRING_END_MARKER)
    }

    fun visit(node: Node) {
        mix(node.javaClass.name)
        when (node) {
            is Text -> mix(node.literal)
            is Code -> mix(node.literal)
            is FencedCodeBlock -> {
                mix(node.fenceChar.code)
                mix(node.fenceLength)
                mix(node.fenceIndent)
                mix(node.info)
                mix(node.literal)
            }
            is IndentedCodeBlock -> mix(node.literal)
            is HtmlInline -> mix(node.literal)
            is HtmlBlock -> mix(node.literal)
            is Heading -> mix(node.level)
            is Link -> {
                mix(node.destination)
                mix(node.title)
            }
            is Image -> {
                mix(node.destination)
                mix(node.title)
            }
            is OrderedList -> {
                mix(node.startNumber)
                mix(node.delimiter.code)
                mix(if (node.isTight) 1 else 0)
            }
            is BulletList -> {
                mix(node.bulletMarker.code)
                mix(if (node.isTight) 1 else 0)
            }
            is ListBlock -> mix(if (node.isTight) 1 else 0)
            is LinkReferenceDefinition -> {
                mix(node.label)
                mix(node.destination)
                mix(node.title)
            }
            is Delimited -> {
                mix(node.openingDelimiter)
                mix(node.closingDelimiter)
            }
        }

        var child = node.firstChild
        while (child != null) {
            visit(child)
            child = child.next
        }
        mix(NODE_END_MARKER)
    }

    visit(root)
    return hash
}

private const val HASH_SEED = 1_125_899_906_842_597L
private const val HASH_MULTIPLIER = 1_099_511_628_211L
private const val NULL_MARKER = -1
private const val STRING_END_MARKER = -2
private const val NODE_END_MARKER = -3
