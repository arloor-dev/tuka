package com.anonymous.stocknative.nativeapp.core.util

import org.junit.Assert.assertEquals
import org.junit.Test
import java.time.ZonedDateTime

class DateUtilsTest {
    @Test
    fun `nextMinuteTimeOfDay uses the following minute in Shanghai`() {
        val now = ZonedDateTime.of(2026, 8, 27, 20, 53, 10, 0, ScheduleTimezone)
        assertEquals("20:54", nextMinuteTimeOfDay(now))
    }

    @Test
    fun `nextMinuteTimeOfDay wraps midnight`() {
        val now = ZonedDateTime.of(2026, 8, 27, 23, 59, 40, 0, ScheduleTimezone)
        assertEquals("00:00", nextMinuteTimeOfDay(now))
    }
}
