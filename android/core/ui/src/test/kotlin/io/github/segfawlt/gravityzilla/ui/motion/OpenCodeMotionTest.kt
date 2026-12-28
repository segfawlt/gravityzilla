// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui.motion

import io.github.segfawlt.gravityzilla.ui.RollingNumberAlignment
import io.github.segfawlt.gravityzilla.ui.RollingNumberMetrics
import io.github.segfawlt.gravityzilla.ui.RollingNumberModel
import io.github.segfawlt.gravityzilla.ui.RollingNumberStyle
import java.util.Locale
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class OpenCodeMotionTest {
    @Test
    fun allFourteenMotionRolesCollapseToReducedUnderReduceMotion() {
        assertEquals(14, MotionRole.entries.size)
        val reducedCurve = MotionRole.Reduced.curve()
        for (role in MotionRole.entries) {
            assertEquals(reducedCurve, role.curve(MotionPhase.Enter, reduceMotion = true))
            assertEquals(reducedCurve, role.curve(MotionPhase.Exit, reduceMotion = true))
        }
    }

    @Test
    fun criticallyDampedSpringSolverConvergesMonotonicallyToTarget() {
        val solver = SpringSolver.of(
            duration = 0.30,
            bounce = 0.0,
            value = 0.0,
            velocity = 0.0,
            target = 1.0,
            positionEpsilon = 0.001,
            velocityEpsilon = 0.01,
        )
        var prev = solver.value
        repeat(120) {
            val step = solver.step(dt = 1.0 / 60.0, snapWhenSettled = true)
            assertTrue("value should progress monotonically: $prev -> ${step.value}", step.value >= prev - 1e-9)
            assertTrue("critically damped spring should not overshoot 1.0: ${step.value}", step.value <= 1.0 + 1e-6)
            prev = step.value
        }
        assertTrue(solver.isSettled)
        assertEquals(1.0, solver.value, 1e-4)
    }

    @Test
    fun rollingNumberModelHandlesPlaceTransitionsForNineToTenAndHundredToFortyTwo() {
        val metrics = object : RollingNumberMetrics {
            override val lineHeight: Float = 20f
            override val ascender: Float = 16f
            override fun advance(glyph: String): Float = 10f
        }
        val model = RollingNumberModel()
        val style = RollingNumberStyle.Native

        model.sync("9", Locale.US, animated = false, style = style, nowSeconds = 0.0)
        assertFalse(model.isMoving)

        model.sync("10", Locale.US, animated = true, style = style, nowSeconds = 0.016)
        assertTrue(model.isMoving)
        var frame = model.frame(0.05, metrics, style, alignment = RollingNumberAlignment.Start)
        assertTrue(frame.slots.size >= 2)

        model.sync("100", Locale.US, animated = false, style = style, nowSeconds = 0.1)
        model.sync("42", Locale.US, animated = true, style = style, nowSeconds = 0.116)
        assertTrue(model.isMoving)
        var settled = false
        var t = 0.116
        repeat(120) {
            t += 1.0 / 60.0
            frame = model.frame(t, metrics, style, alignment = RollingNumberAlignment.Start)
            if (frame.isSettled) settled = true
        }
        assertTrue("rolling number should settle after transition", settled)
        assertEquals("42", model.shownText)
    }
}
