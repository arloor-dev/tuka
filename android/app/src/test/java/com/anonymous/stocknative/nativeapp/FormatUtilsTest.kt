package com.anonymous.stocknative.nativeapp

import com.anonymous.stocknative.nativeapp.core.util.formatBytes
import org.junit.Assert.assertEquals
import org.junit.Test

class FormatUtilsTest {
    @Test
    fun format_bytes_handles_units() {
        assertEquals("-", formatBytes(0))
        assertEquals("512 B", formatBytes(512))
        assertEquals("1.0 KB", formatBytes(1024))
    }
}