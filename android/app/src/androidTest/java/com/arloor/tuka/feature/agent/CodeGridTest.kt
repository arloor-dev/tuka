package com.arloor.tuka.feature.agent

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.view.View.MeasureSpec
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class CodeGridTest {
    @Test fun reusedViewRebindsEvenWhenTheSourceIsIdentical() {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        instrumentation.runOnMainSync {
            val view = CodeGridView(instrumentation.targetContext)
            view.bind("中文", 32f, 42f)
            view.resetForReuse()
            assertTrue(view.text.isEmpty())
            view.bind("中文", 32f, 42f)
            assertEquals("中文", view.text.toString())
            view.resetForReuse()
            view.bind("new", 32f, 42f)
            assertEquals("new", view.text.toString())
        }
    }

    @Test fun mixedRowsUseTheSameColumnsAfterFontChanges() {
        val rows = listOf(
            "┌────────────┐",
            "│宿舍（8床） │",
            "│公共厕所    │",
            "│A\t餐厅     │",
            "│e\u0301 👨‍💻        │",
            "│↑ 向上探索  │",
            "└────────────┘",
            "0123456789abcd",
        )
        val source = rows.joinToString("\n")
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        instrumentation.runOnMainSync {
            val view = CodeGridView(instrumentation.targetContext)
            val unconstrained = MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED)
            for (size in listOf(31.5f, 24f, 40.75f)) {
                view.bind(source, size, size * 1.4f)
                view.measure(unconstrained, unconstrained)
                view.layout(0, 0, view.measuredWidth, view.measuredHeight)
                val bitmap = Bitmap.createBitmap(view.width, view.height, Bitmap.Config.ARGB_8888)
                view.draw(Canvas(bitmap))
                assertTrue(view.isTextSelectable)
                assertEquals(source, view.text.toString())
                val layout = view.layout
                assertEquals(rows.size, layout.lineCount)
                val cell = layout.getPrimaryHorizontal(1)
                assertTrue(cell > 0)
                // Test the painted rule, not only the advance reported by the text engine.
                for (y in layout.getLineTop(1) until layout.getLineTop(6)) {
                    assertTrue("gap at y=$y ($size)", Color.alpha(bitmap.getPixel((13.5f * cell).toInt(), y)) > 0)
                }
                rows.forEachIndexed { index, row ->
                    val last = layout.getLineStart(index) + row.length - 1
                    assertEquals("$row ($size)", 13 * cell, layout.getPrimaryHorizontal(last), 0.1f)
                    assertEquals("$row ($size)", 14 * cell, layout.getLineWidth(index), 0.1f)
                }
            }
        }
    }
}
