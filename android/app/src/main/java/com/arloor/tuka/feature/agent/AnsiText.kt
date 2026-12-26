package com.arloor.tuka.feature.agent

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration

private const val ESC = '\u001B'

internal fun hasAnsi(text: String): Boolean = text.indexOf(ESC) >= 0

/** 去除 ANSI CSI / OSC 转义序列并将 CRLF / 同行 CR 覆盖规范为干净文本，供复制与纯文本预览使用。 */
internal fun stripAnsi(raw: String): String {
    if (raw.isEmpty()) return ""
    val cleaned = normalizeTerminalCarriageReturns(raw)
    if (!hasAnsi(cleaned)) return cleaned
    val out = StringBuilder(cleaned.length)
    var i = 0
    while (i < cleaned.length) {
        if (cleaned[i] == ESC) {
            i = skipEscapeSequence(cleaned, i)
        } else {
            out.append(cleaned[i])
            i++
        }
    }
    return out.toString()
}

/** 将包含 ANSI SGR 序列的终端输出解析为带颜色/样式的 AnnotatedString。 */
internal fun parseAnsiAnnotatedString(
    raw: String,
    isDark: Boolean,
    defaultColor: Color,
): AnnotatedString = parseAnsiLogChunks(raw, linesPerChunk = Int.MAX_VALUE, isDark = isDark, defaultColor = defaultColor)
    .firstOrNull()
    ?: AnnotatedString("")

internal data class AnsiLogChunk(
    val id: Int,
    val text: AnnotatedString,
)

private data class AnsiStyleState(
    var fg: Color? = null,
    var bg: Color? = null,
    var bold: Boolean = false,
    var dim: Boolean = false,
    var italic: Boolean = false,
    var underline: Boolean = false,
    var strike: Boolean = false,
) {
    fun reset() {
        fg = null
        bg = null
        bold = false
        dim = false
        italic = false
        underline = false
        strike = false
    }

    fun copyState(): AnsiStyleState = copy()

    fun toSpanStyle(defaultColor: Color): SpanStyle? {
        val effectiveFg = when {
            fg != null -> if (dim) fg!!.copy(alpha = 0.65f) else fg
            dim -> defaultColor.copy(alpha = 0.65f)
            else -> null
        }
        val hasStyle = effectiveFg != null || bg != null || bold || italic || underline || strike
        if (!hasStyle) return null
        val deco = when {
            underline && strike -> TextDecoration.combine(listOf(TextDecoration.Underline, TextDecoration.LineThrough))
            underline -> TextDecoration.Underline
            strike -> TextDecoration.LineThrough
            else -> null
        }
        return SpanStyle(
            color = effectiveFg ?: Color.Unspecified,
            background = bg ?: Color.Unspecified,
            fontWeight = if (bold) FontWeight.SemiBold else null,
            fontStyle = if (italic) FontStyle.Italic else null,
            textDecoration = deco,
        )
    }

    fun applySgr(paramsStr: String, palette: Array<Color>) {
        val codes = if (paramsStr.isEmpty()) {
            listOf(0)
        } else {
            paramsStr.split(';').map { it.toIntOrNull() ?: 0 }
        }
        var idx = 0
        while (idx < codes.size) {
            when (val c = codes[idx]) {
                0 -> reset()
                1 -> bold = true
                2 -> dim = true
                3 -> italic = true
                4 -> underline = true
                9 -> strike = true
                22 -> {
                    bold = false
                    dim = false
                }
                23 -> italic = false
                24 -> underline = false
                29 -> strike = false
                in 30..37 -> fg = palette[c - 30]
                39 -> fg = null
                in 40..47 -> bg = palette[c - 40].copy(alpha = 0.28f)
                49 -> bg = null
                in 90..97 -> fg = palette[8 + (c - 90)]
                in 100..107 -> bg = palette[8 + (c - 100)].copy(alpha = 0.28f)
                38, 48 -> {
                    val isFg = c == 38
                    val mode = codes.getOrNull(idx + 1)
                    val parsed = when (mode) {
                        5 -> {
                            val n = codes.getOrNull(idx + 2)
                            idx += 2
                            n?.let { ansi256Color(it, palette) }
                        }
                        2 -> {
                            val r = codes.getOrNull(idx + 2)?.coerceIn(0, 255)
                            val g = codes.getOrNull(idx + 3)?.coerceIn(0, 255)
                            val b = codes.getOrNull(idx + 4)?.coerceIn(0, 255)
                            idx += 4
                            if (r != null && g != null && b != null) Color(r, g, b) else null
                        }
                        else -> null
                    }
                    if (parsed != null) {
                        if (isFg) fg = parsed else bg = parsed.copy(alpha = 0.28f)
                    }
                }
            }
            idx++
        }
    }
}

/**
 * 将终端输出按 [linesPerChunk] 行切分为多个 [AnnotatedString] 块，跨块保留 ANSI SGR 样式，
 * 供 `LazyColumn` 虚拟化渲染大日志。
 */
internal fun parseAnsiLogChunks(
    raw: String,
    linesPerChunk: Int = 36,
    isDark: Boolean,
    defaultColor: Color,
): List<AnnotatedString> {
    if (raw.isEmpty()) return emptyList()
    val normalized = normalizeTerminalCarriageReturns(raw)
    val palette = if (isDark) DarkAnsiPalette else LightAnsiPalette
    val state = AnsiStyleState()
    return parseAnsiSegmentToChunks(normalized, state, linesPerChunk, palette, defaultColor).first
}

/**
 * 增量 ANSI 日志分块器：当新输出以已提交块的前缀开头时，只重解析尾部未满块与新增文本（O(delta)），
 * 避免流式刷屏时每帧全量重解析整段日志。
 */
internal class IncrementalAnsiLogChunker(
    private val linesPerChunk: Int = 36,
    private val isDark: Boolean = true,
    private val defaultColor: Color = Color(0xFFE6EAF2),
) {
    private val palette = if (isDark) DarkAnsiPalette else LightAnsiPalette
    private var lastRaw: String = ""
    private var committedRawLength: Int = 0
    private var committedStyle = AnsiStyleState()
    private val committedChunks = mutableListOf<AnsiLogChunk>()
    private var cachedResult: List<AnsiLogChunk> = emptyList()

    fun update(raw: String): List<AnsiLogChunk> {
        if (raw == lastRaw) return cachedResult
        if (raw.isEmpty()) {
            lastRaw = ""
            committedRawLength = 0
            committedStyle = AnsiStyleState()
            committedChunks.clear()
            cachedResult = emptyList()
            return cachedResult
        }
        val canReusePrefix = committedRawLength > 0 &&
            raw.length >= committedRawLength &&
            raw.regionMatches(0, lastRaw, 0, committedRawLength)
        if (!canReusePrefix) {
            committedRawLength = 0
            committedStyle = AnsiStyleState()
            committedChunks.clear()
        }

        val tailRaw = raw.substring(committedRawLength)
        // Find where the last complete linesPerChunk boundary ends in tailRaw so we can commit full chunks
        // only when tailRaw doesn't contain a bare '\r' that could still be overwritten on the final line.
        val normalizedTail = normalizeTerminalCarriageReturns(tailRaw)
        val workingStyle = committedStyle.copyState()
        val (tailTexts, splitIndices, splitStyles) = parseAnsiSegmentDetailed(
            text = normalizedTail,
            state = workingStyle,
            linesPerChunk = linesPerChunk,
            palette = palette,
            defaultColor = defaultColor,
            rawForBoundary = if ('\r' !in tailRaw) tailRaw else null,
        )

        // Commit all full chunks except the final chunk (which may still receive appended bytes).
        val fullCount = (tailTexts.size - 1).coerceAtLeast(0)
        if (fullCount > 0 && splitIndices.size >= fullCount) {
            val baseId = committedChunks.size
            for (i in 0 until fullCount) {
                committedChunks += AnsiLogChunk(id = baseId + i, text = tailTexts[i])
            }
            committedRawLength += splitIndices[fullCount - 1]
            committedStyle = splitStyles[fullCount - 1].copyState()
        }

        val result = ArrayList<AnsiLogChunk>(committedChunks.size + (tailTexts.size - fullCount))
        result.addAll(committedChunks)
        val startIdx = if (fullCount > 0 && splitIndices.size >= fullCount) fullCount else 0
        for (i in startIdx until tailTexts.size) {
            result += AnsiLogChunk(id = result.size, text = tailTexts[i])
        }
        lastRaw = raw
        cachedResult = result
        return result
    }
}

private data class ParsedSegmentResult(
    val chunks: List<AnnotatedString>,
    val boundaryOffsets: List<Int>,
    val boundaryStyles: List<AnsiStyleState>,
)

private fun parseAnsiSegmentToChunks(
    text: String,
    state: AnsiStyleState,
    linesPerChunk: Int,
    palette: Array<Color>,
    defaultColor: Color,
): Pair<List<AnnotatedString>, AnsiStyleState> {
    val detailed = parseAnsiSegmentDetailed(text, state, linesPerChunk, palette, defaultColor, null)
    return detailed.chunks to state
}

private fun parseAnsiSegmentDetailed(
    text: String,
    state: AnsiStyleState,
    linesPerChunk: Int,
    palette: Array<Color>,
    defaultColor: Color,
    rawForBoundary: String?,
): ParsedSegmentResult {
    val chunks = mutableListOf<AnnotatedString>()
    val boundaries = mutableListOf<Int>()
    val styles = mutableListOf<AnsiStyleState>()
    var builder = AnnotatedString.Builder()
    var linesInChunk = 0
    var i = 0

    fun appendStyled(str: String) {
        if (str.isEmpty()) return
        val span = state.toSpanStyle(defaultColor)
        if (span != null) {
            builder.pushStyle(span)
            builder.append(str)
            builder.pop()
        } else {
            builder.append(str)
        }
    }

    fun flushChunk(endOffset: Int) {
        chunks += builder.toAnnotatedString()
        if (rawForBoundary != null) {
            boundaries += endOffset
            styles += state.copyState()
        }
        builder = AnnotatedString.Builder()
        linesInChunk = 0
    }

    while (i < text.length) {
        if (text[i] == ESC) {
            val next = i + 1
            if (next < text.length && text[next] == '[') {
                var j = next + 1
                while (j < text.length && text[j].code !in 0x40..0x7E) j++
                if (j < text.length) {
                    if (text[j] == 'm') {
                        state.applySgr(text.substring(next + 1, j), palette)
                    }
                    i = j + 1
                } else {
                    i = text.length
                }
            } else {
                i = skipEscapeSequence(text, i)
            }
            continue
        }

        // Scan plain text up to next ESC or newline.
        val start = i
        while (i < text.length && text[i] != ESC && text[i] != '\n') {
            i++
        }
        if (i > start) {
            appendStyled(text.substring(start, i))
        }
        if (i < text.length && text[i] == '\n') {
            linesInChunk++
            i++
            if (linesInChunk >= linesPerChunk && i < text.length) {
                flushChunk(i)
            } else {
                appendStyled("\n")
            }
        }
    }
    if (builder.length > 0 || chunks.isEmpty()) {
        chunks += builder.toAnnotatedString()
    }
    return ParsedSegmentResult(chunks, boundaries, styles)
}

private fun skipEscapeSequence(s: String, start: Int): Int {
    val next = start + 1
    if (next >= s.length) return s.length
    return when (s[next]) {
        '[' -> {
            var j = next + 1
            while (j < s.length && s[j].code !in 0x40..0x7E) j++
            if (j < s.length) j + 1 else s.length
        }
        ']' -> {
            // OSC terminated by BEL (\u0007) or ST (ESC \)
            var j = next + 1
            while (j < s.length) {
                if (s[j] == '\u0007') return j + 1
                if (s[j] == ESC && j + 1 < s.length && s[j + 1] == '\\') return j + 2
                j++
            }
            s.length
        }
        else -> minOf(start + 2, s.length)
    }
}

private fun normalizeTerminalCarriageReturns(raw: String): String {
    if ('\r' !in raw) return raw
    val crlfNormalized = raw.replace("\r\n", "\n")
    if ('\r' !in crlfNormalized) return crlfNormalized
    return crlfNormalized.split('\n').joinToString("\n") { line ->
        if ('\r' !in line) line else line.substringAfterLast('\r')
    }
}

private fun ansi256Color(index: Int, palette: Array<Color>): Color? {
    if (index !in 0..255) return null
    if (index < 16) return palette[index]
    if (index < 232) {
        val n = index - 16
        val r = n / 36
        val g = (n % 36) / 6
        val b = n % 6
        fun level(v: Int) = if (v == 0) 0 else 55 + v * 40
        return Color(level(r), level(g), level(b))
    }
    val gray = 8 + (index - 232) * 10
    return Color(gray, gray, gray)
}

private val DarkAnsiPalette = arrayOf(
    Color(0xFF5A6478), // 30 black (brightened for dark bg)
    Color(0xFFF87171), // 31 red
    Color(0xFF4ADE80), // 32 green
    Color(0xFFFACC15), // 33 yellow
    Color(0xFF60A5FA), // 34 blue
    Color(0xFFC084FC), // 35 magenta
    Color(0xFF22D3EE), // 36 cyan
    Color(0xFFE6EAF2), // 37 white
    Color(0xFF8C96AA), // 90 bright black
    Color(0xFFFCA5A5), // 91 bright red
    Color(0xFF86EFAC), // 92 bright green
    Color(0xFFFDE047), // 93 bright yellow
    Color(0xFF93C5FD), // 94 bright blue
    Color(0xFFD8B4FE), // 95 bright magenta
    Color(0xFF67E8F9), // 96 bright cyan
    Color(0xFFFFFFFF), // 97 bright white
)

private val LightAnsiPalette = arrayOf(
    Color(0xFF1F2937), // 30 black
    Color(0xFFDC2626), // 31 red
    Color(0xFF15803D), // 32 green
    Color(0xFFB45309), // 33 yellow
    Color(0xFF1D4ED8), // 34 blue
    Color(0xFF7E22CE), // 35 magenta
    Color(0xFF0E7490), // 36 cyan
    Color(0xFF6B7280), // 37 white
    Color(0xFF6B7280), // 90 bright black
    Color(0xFFEF4444), // 91 bright red
    Color(0xFF16A34A), // 92 bright green
    Color(0xFFD97706), // 93 bright yellow
    Color(0xFF2563EB), // 94 bright blue
    Color(0xFF9333EA), // 95 bright magenta
    Color(0xFF0891B2), // 96 bright cyan
    Color(0xFF374151), // 97 bright white
)
