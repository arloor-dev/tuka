package com.arloor.tuka.feature.agent

import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Typeface
import android.icu.lang.UCharacter
import android.icu.lang.UProperty
import android.icu.text.BreakIterator
import android.text.SpannableStringBuilder
import android.text.Spanned
import android.text.style.ReplacementSpan
import android.util.TypedValue
import androidx.appcompat.widget.AppCompatTextView
import java.util.Locale
import kotlin.math.roundToInt

/** One integer pixel advance for ASCII and the same unit for fallback font spans. */
internal class CodeGridView(context: Context) : AppCompatTextView(context) {
    private var source: String? = null
    private var fontPx = 0f
    private var linePx = 0f

    init {
        includeFontPadding = false
        isEmojiCompatEnabled = false
        typeface = Typeface.MONOSPACE
        letterSpacing = 0f
        fontFeatureSettings = "'liga' 0, 'calt' 0, 'kern' 0"
        paint.isSubpixelText = true
        setTextIsSelectable(true)
        setHorizontallyScrolling(true)
        setPadding(0, 0, 0, 0)
    }

    fun resetForReuse() {
        clearFocus()
        scrollTo(0, 0)
        source = null
        text = null
    }

    fun bind(code: String, fontSize: Float, lineHeight: Float) {
        if (source == code && fontPx == fontSize && linePx == lineHeight) return
        source = code
        fontPx = fontSize
        linePx = lineHeight
        setTextSize(TypedValue.COMPLEX_UNIT_PX, fontSize)
        setLineSpacing(lineHeight - paint.getFontMetricsInt(null), 1f)
        textScaleX = 1f
        val advance = paint.measureText("0")
        val cell = advance.roundToInt().coerceAtLeast(1)
        textScaleX = cell / advance
        text = if (code.all { it in ' '..'~' || it == '\n' }) code else gridText(code, cell)
    }
}

private fun gridText(code: String, cell: Int): CharSequence {
    val text = SpannableStringBuilder(code)
    val breaks = BreakIterator.getCharacterInstance(Locale.ROOT).apply { setText(code) }
    var column = 0
    var start = breaks.first()
    while (start < code.length) {
        val end = breaks.next()
        val cp = code.codePointAt(start)
        when {
            code[start] == '\n' || code[start] == '\r' -> column = 0
            code[start] in ' '..'~' && end == start + 1 -> column++
            else -> {
                val columns = when {
                    code[start] == '\t' -> 4 - column % 4
                    cp in 0x1f1e6..0x1f1ff && end - start == 4 -> 2 // Flag pair
                    code[end - 1] == '\ufe0f' || code[end - 1] == '\u20e3' -> 2
                    Character.getType(cp) in zeroWidthTypes -> 0
                    else -> when (UCharacter.getIntPropertyValue(cp, UProperty.EAST_ASIAN_WIDTH)) {
                        UCharacter.EastAsianWidth.WIDE, UCharacter.EastAsianWidth.FULLWIDTH -> 2
                        else -> 1 // Ambiguous characters, including box drawing, occupy one cell.
                    }
                }
                text.setSpan(GridSpan(columns * cell), start, end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
                column += columns
            }
        }
        start = end
    }
    return text
}

private val zeroWidthTypes = setOf(
    Character.NON_SPACING_MARK.toInt(), Character.ENCLOSING_MARK.toInt(),
    Character.FORMAT.toInt(), Character.CONTROL.toInt(),
)

// Preserve the original UTF-16 range for selection and copy. Never replace tabs or add padding.
private class GridSpan(private val width: Int) : ReplacementSpan() {
    override fun getSize(paint: Paint, text: CharSequence, start: Int, end: Int, fm: Paint.FontMetricsInt?): Int {
        if (fm != null) paint.getFontMetricsInt(fm)
        return width
    }

    override fun draw(
        canvas: Canvas, text: CharSequence, start: Int, end: Int, x: Float,
        top: Int, y: Int, bottom: Int, paint: Paint,
    ) {
        val ch = text[start]
        if (width == 0 || ch == '\t') return
        // A font's vertical rules only fill the em, not the extra line spacing.
        // Join common box edges at the actual line boundaries.
        if (ch in "─│┌┐└┘├┤┬┴┼━┃") {
            val cx = x + width / 2f
            val cy = (top + bottom) / 2f
            val half = (width * if (ch == '┃' || ch == '━') 0.13f else 0.065f).coerceAtLeast(0.5f)
            if (ch !in "│┃") {
                val left = if (ch in "┌└├") cx - half else x
                val right = if (ch in "┐┘┤") cx + half else x + width
                canvas.drawRect(left, cy - half, right, cy + half, paint)
            }
            if (ch !in "─━") {
                val from = if (ch in "┌┐┬") cy else top.toFloat()
                val to = if (ch in "└┘┴") cy else bottom.toFloat()
                canvas.drawRect(cx - half, from, cx + half, to, paint)
            }
            return
        }
        val advance = paint.measureText(text, start, end)
        if (advance <= 0f) return
        val scale = if (advance > width || ch in '─'..'╿') width / advance else 1f
        canvas.save()
        canvas.translate(x + (width - advance * scale) / 2f, y.toFloat())
        canvas.scale(scale, 1f)
        canvas.drawText(text, start, end, 0f, 0f, paint)
        canvas.restore()
    }
}
