package io.github.segfawlt.gravityzilla.app.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class DualDrawerGestureTest {
    private val containerWidthPx = 1080f
    private val leftWidthPx = 800f
    private val rightWidthPx = 900f
    private val rightEdgeExclusionPx = 84f // 28dp * 3x

    @Test
    fun rightEdgeSwipeWhenClosedIsIgnoredForSystemBack() {
        val target = resolveInitialDrawerDragTarget(
            startX = containerWidthPx - rightEdgeExclusionPx,
            dragDeltaX = -20f,
            containerWidthPx = containerWidthPx,
            rightEdgeExclusionPx = rightEdgeExclusionPx,
            leftOpen = false,
            rightOpen = false,
            leftEnabled = true,
            rightEnabled = true,
        )
        assertEquals(DrawerDragTarget.IGNORE, target)
    }

    @Test
    fun midScreenRightToLeftSwipeOpensRightDrawerWhenPastThreshold() {
        val target = resolveInitialDrawerDragTarget(
            startX = 700f,
            dragDeltaX = -16f,
            containerWidthPx = containerWidthPx,
            rightEdgeExclusionPx = rightEdgeExclusionPx,
            leftOpen = false,
            rightOpen = false,
            leftEnabled = true,
            rightEnabled = true,
        )
        assertEquals(DrawerDragTarget.RIGHT, target)

        val belowThreshold = stepDrawerDrag(
            target = target,
            currentOffsetPx = 0f,
            dragAmountX = -(rightWidthPx * DRAWER_COMMIT_FRACTION - 10f),
            leftWidthPx = leftWidthPx,
            rightWidthPx = rightWidthPx,
        )
        assertFalse(settleDrawerDrag(target, belowThreshold, leftWidthPx, rightWidthPx))

        val atThreshold = stepDrawerDrag(
            target = target,
            currentOffsetPx = 0f,
            dragAmountX = -(rightWidthPx * DRAWER_COMMIT_FRACTION + 2f),
            leftWidthPx = leftWidthPx,
            rightWidthPx = rightWidthPx,
        )
        assertTrue(settleDrawerDrag(target, atThreshold, leftWidthPx, rightWidthPx))
        assertEquals(
            rightWidthPx,
            stepDrawerDrag(target, atThreshold, -5000f, leftWidthPx, rightWidthPx),
            0.01f,
        )
        assertEquals(
            0f,
            stepDrawerDrag(target, atThreshold, 5000f, leftWidthPx, rightWidthPx),
            0.01f,
        )
    }

    @Test
    fun rightToLeftSwipeIgnoredWhenRightDrawerDisabled() {
        val target = resolveInitialDrawerDragTarget(
            startX = 600f,
            dragDeltaX = -20f,
            containerWidthPx = containerWidthPx,
            rightEdgeExclusionPx = rightEdgeExclusionPx,
            leftOpen = false,
            rightOpen = false,
            leftEnabled = true,
            rightEnabled = false,
        )
        assertEquals(DrawerDragTarget.IGNORE, target)
    }

    @Test
    fun leftSwipeLocksToLeftDrawerAndNeverCrossOpensRight() {
        val target = resolveInitialDrawerDragTarget(
            startX = 200f,
            dragDeltaX = 18f,
            containerWidthPx = containerWidthPx,
            rightEdgeExclusionPx = rightEdgeExclusionPx,
            leftOpen = false,
            rightOpen = false,
            leftEnabled = true,
            rightEnabled = true,
        )
        assertEquals(DrawerDragTarget.LEFT, target)

        val reversed = stepDrawerDrag(
            target = target,
            currentOffsetPx = -leftWidthPx + 100f,
            dragAmountX = -500f,
            leftWidthPx = leftWidthPx,
            rightWidthPx = rightWidthPx,
        )
        assertEquals(-leftWidthPx, reversed, 0.01f)
        assertFalse(settleDrawerDrag(target, reversed, leftWidthPx, rightWidthPx))
    }

    @Test
    fun draggingOpenRightDrawerRightClosesPastThreshold() {
        val target = resolveInitialDrawerDragTarget(
            startX = 950f,
            dragDeltaX = 20f,
            containerWidthPx = containerWidthPx,
            rightEdgeExclusionPx = rightEdgeExclusionPx,
            leftOpen = false,
            rightOpen = true,
            leftEnabled = true,
            rightEnabled = true,
        )
        assertEquals(DrawerDragTarget.RIGHT, target)

        val stillOpen = stepDrawerDrag(
            target = target,
            currentOffsetPx = rightWidthPx,
            dragAmountX = rightWidthPx * DRAWER_COMMIT_FRACTION - 10f,
            leftWidthPx = leftWidthPx,
            rightWidthPx = rightWidthPx,
        )
        assertTrue(settleDrawerDrag(target, stillOpen, leftWidthPx, rightWidthPx, wasOpen = true))

        val closed = stepDrawerDrag(
            target = target,
            currentOffsetPx = rightWidthPx,
            dragAmountX = rightWidthPx * DRAWER_COMMIT_FRACTION + 5f,
            leftWidthPx = leftWidthPx,
            rightWidthPx = rightWidthPx,
        )
        assertFalse(settleDrawerDrag(target, closed, leftWidthPx, rightWidthPx, wasOpen = true))
    }

    @Test
    fun fastFlickOpensOrCancelsDrawersBeforeDistanceThreshold() {
        val shortLeftOpen = -leftWidthPx + 40f
        assertTrue(
            settleDrawerDrag(
                target = DrawerDragTarget.LEFT,
                offsetPx = shortLeftOpen,
                leftWidthPx = leftWidthPx,
                rightWidthPx = rightWidthPx,
                wasOpen = false,
                velocityX = 1800f,
                flingVelocityPxPerSec = 1560f,
            ),
        )
        val almostOpenLeft = -40f
        assertFalse(
            settleDrawerDrag(
                target = DrawerDragTarget.LEFT,
                offsetPx = almostOpenLeft,
                leftWidthPx = leftWidthPx,
                rightWidthPx = rightWidthPx,
                wasOpen = true,
                velocityX = -1800f,
                flingVelocityPxPerSec = 1560f,
            ),
        )

        val shortRightOpen = 40f
        assertTrue(
            settleDrawerDrag(
                target = DrawerDragTarget.RIGHT,
                offsetPx = shortRightOpen,
                leftWidthPx = leftWidthPx,
                rightWidthPx = rightWidthPx,
                wasOpen = false,
                velocityX = -1800f,
                flingVelocityPxPerSec = 1560f,
            ),
        )
        val almostOpenRight = rightWidthPx - 40f
        assertFalse(
            settleDrawerDrag(
                target = DrawerDragTarget.RIGHT,
                offsetPx = almostOpenRight,
                leftWidthPx = leftWidthPx,
                rightWidthPx = rightWidthPx,
                wasOpen = true,
                velocityX = 1800f,
                flingVelocityPxPerSec = 1560f,
            ),
        )
        assertFalse(
            settleDrawerDrag(
                target = DrawerDragTarget.LEFT,
                offsetPx = shortLeftOpen,
                leftWidthPx = leftWidthPx,
                rightWidthPx = rightWidthPx,
                wasOpen = false,
                velocityX = 1559f,
                flingVelocityPxPerSec = 1560f,
            ),
        )
    }
}
