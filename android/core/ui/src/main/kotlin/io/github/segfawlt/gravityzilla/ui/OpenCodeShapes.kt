// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui

import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Shapes
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import kotlin.math.max
import kotlin.math.min

object OpenCodeRadius {
    val xs: Dp = 4.dp
    val sm: Dp = 6.dp
    val fill: Dp = 8.dp
    val control: Dp = 8.dp
    val card: Dp = 10.dp
    val tile: Dp = 10.dp
    val panel: Dp = 12.dp
    val sheet: Dp = 16.dp
    val bubble: Dp = 18.dp
}

object OpenCodeShape {
    val capsule = RoundedCornerShape(percent = 50)
    val control = RoundedCornerShape(OpenCodeRadius.fill)
    val circle = CircleShape
    val card = RoundedCornerShape(OpenCodeRadius.card)
    val panel = RoundedCornerShape(OpenCodeRadius.panel)
    val sheet = RoundedCornerShape(OpenCodeRadius.sheet)
    val fill = RoundedCornerShape(OpenCodeRadius.fill)
    val bubble = RoundedCornerShape(OpenCodeRadius.bubble)
    val sheetTop = RoundedCornerShape(topStart = OpenCodeRadius.sheet, topEnd = OpenCodeRadius.sheet)
}

val OpenCodeShapes = Shapes(
    extraSmall = RoundedCornerShape(OpenCodeRadius.sm),
    small = RoundedCornerShape(OpenCodeRadius.sm),
    medium = RoundedCornerShape(OpenCodeRadius.fill),
    large = RoundedCornerShape(OpenCodeRadius.card),
    extraLarge = RoundedCornerShape(OpenCodeRadius.sheet),
)

object OpenCodeShapeGeometry {
    fun radius(radius: Float, height: Float): Float = min(max(0f, radius), max(0f, height) / 2)
}

object OpenCodeSpacing {
    val s1: Dp = 1.dp
    val s2: Dp = 2.dp
    val s4: Dp = 4.dp
    val s6: Dp = 6.dp
    val s8: Dp = 8.dp
    val s10: Dp = 10.dp
    val s12: Dp = 12.dp
    val s14: Dp = 14.dp
    val s16: Dp = 16.dp
    val s18: Dp = 18.dp
    val s20: Dp = 20.dp
    val s24: Dp = 24.dp
    val s32: Dp = 32.dp
    val screenHorizontal: Dp = s16
    val stack: Dp = s8
    val group: Dp = s12
    val readableColumnWidth: Dp = 720.dp
}
