// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui.motion

import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.interaction.InteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.composed
import androidx.compose.ui.graphics.graphicsLayer

fun Modifier.motionPressable(
    interactionSource: InteractionSource,
    pressedScale: Float = MotionTunables.PRESS_SCALE,
): Modifier = composed {
    val pressed by interactionSource.collectIsPressedAsState()
    val reduceMotion = LocalOpenCodeMotion.current
    val scale by animateFloatAsState(
        targetValue = if (pressed && !reduceMotion) pressedScale else 1f,
        animationSpec = MotionRole.Press.animation(
            phase = if (pressed) MotionPhase.Enter else MotionPhase.Exit,
            reduceMotion = reduceMotion,
        ),
        label = "motionPressableScale",
    )
    graphicsLayer {
        scaleX = scale
        scaleY = scale
    }
}
