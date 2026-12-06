package com.anonymous.stocknative.nativeapp.feature.schedules

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class CopiedScheduleNameTest {
    @Test
    fun `appends copy suffix within max length`() {
        assertEquals("早报 副本", copiedScheduleName("早报"))
    }

    @Test
    fun `truncates long names so suffix still fits`() {
        val name = "x".repeat(SCHEDULE_NAME_MAX)
        val copied = copiedScheduleName(name)
        assertTrue(copied.endsWith(COPY_NAME_SUFFIX))
        assertEquals(SCHEDULE_NAME_MAX, copied.length)
    }
}
