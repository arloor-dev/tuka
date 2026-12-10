package com.anonymous.stocknative.nativeapp.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class LoadingSpinnerTest {
    @Test
    fun computeSpinnerArc_neverCollapsesToZeroSweepDot() {
        for (elapsed in 0L..7000L step 37L) {
            val arc = computeSpinnerArc(elapsed)
            assertTrue(
                "sweepAngle at ${elapsed}ms should stay clearly visible, was ${arc.sweepAngle}",
                arc.sweepAngle in 24f..294.01f,
            )
        }
    }

    @Test
    fun computeSpinnerArc_advancesContinuouslyOverTime() {
        val start = computeSpinnerArc(0L)
        val quarter = computeSpinnerArc(333L)
        val half = computeSpinnerArc(666L)
        val threeQuarters = computeSpinnerArc(999L)

        assertEquals(-90f, start.startAngle, 0.01f)
        assertEquals(24f, start.sweepAngle, 0.01f)
        assertTrue(quarter.sweepAngle > start.sweepAngle)
        assertEquals(294f, half.sweepAngle, 0.01f)
        assertTrue(threeQuarters.startAngle > half.startAngle)
        assertTrue(threeQuarters.sweepAngle < half.sweepAngle)
    }

    @Test
    fun computeSpinnerArc_wrapsSmoothlyAcrossRotationBoundary() {
        val justBefore = computeSpinnerArc(1331L)
        val atBoundary = computeSpinnerArc(1332L)
        val normalizedBefore = ((justBefore.startAngle % 360f) + 360f) % 360f
        val normalizedBoundary = ((atBoundary.startAngle % 360f) + 360f) % 360f

        assertEquals(normalizedBoundary, normalizedBefore, 1.5f)
        assertEquals(atBoundary.sweepAngle, justBefore.sweepAngle, 2f)
    }

    @Test
    fun computeSpinnerArc_clampsNegativeElapsedMillis() {
        assertEquals(computeSpinnerArc(0L), computeSpinnerArc(-500L))
    }

    @Test
    fun computePulseAlpha_respectsDelayAndOscillatesWithinBounds() {
        assertEquals(0.25f, computePulseAlpha(0L, durationMillis = 600, delayMillis = 200), 0.001f)
        assertEquals(0.25f, computePulseAlpha(200L, durationMillis = 600, delayMillis = 200), 0.001f)
        assertEquals(0.625f, computePulseAlpha(500L, durationMillis = 600, delayMillis = 200), 0.001f)
        assertEquals(1.0f, computePulseAlpha(800L, durationMillis = 600, delayMillis = 200), 0.001f)
        assertEquals(0.625f, computePulseAlpha(1100L, durationMillis = 600, delayMillis = 200), 0.001f)
        assertEquals(0.25f, computePulseAlpha(1400L, durationMillis = 600, delayMillis = 200), 0.001f)
    }
}
