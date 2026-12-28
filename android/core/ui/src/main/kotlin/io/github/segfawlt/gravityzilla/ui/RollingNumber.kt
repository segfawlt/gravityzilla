// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.animation.togetherWith
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import io.github.segfawlt.gravityzilla.ui.motion.LocalOpenCodeMotion
import io.github.segfawlt.gravityzilla.ui.motion.MotionPhase
import io.github.segfawlt.gravityzilla.ui.motion.MotionRole

@Composable
fun RollingNumber(
    text: String,
    style: TextStyle = OpenCodeTextStyles.caption1,
    color: Color = OpenCodeTheme.colors.secondaryText,
    modifier: Modifier = Modifier,
) {
    val reduceMotion = LocalOpenCodeMotion.current
    if (reduceMotion || !RollingNumberModel.isRollable(text)) {
        Text(
            text = text,
            style = style.copy(fontFeatureSettings = "tnum"),
            color = color,
            modifier = modifier,
        )
        return
    }
    AnimatedContent(
        targetState = text,
        transitionSpec = {
            val enterSpec = MotionRole.Layout.animation<androidx.compose.ui.unit.IntOffset>(MotionPhase.Enter, false)
            val fadeSpec = MotionRole.Swap.animation<Float>(MotionPhase.Enter, false)
            (fadeIn(fadeSpec) + slideInVertically(enterSpec) { it / 3 }) togetherWith
                (fadeOut(fadeSpec) + slideOutVertically(enterSpec) { -it / 3 })
        },
        label = "rollingNumber",
        modifier = modifier,
    ) { value ->
        Text(
            text = value,
            style = style.copy(fontFeatureSettings = "tnum"),
            color = color,
        )
    }
}
