// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui.motion

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier

@Composable
fun MotionPresence(
    visible: Boolean,
    modifier: Modifier = Modifier,
    role: MotionRole = MotionRole.Collapse,
    content: @Composable () -> Unit,
) {
    val reduceMotion = LocalOpenCodeMotion.current
    val enterFade = fadeIn(animationSpec = role.animation(MotionPhase.Enter, reduceMotion))
    val exitFade = fadeOut(animationSpec = role.animation(MotionPhase.Exit, reduceMotion))
    AnimatedVisibility(
        visible = visible,
        modifier = modifier,
        enter = if (reduceMotion) enterFade else enterFade + expandVertically(
            animationSpec = role.animation(MotionPhase.Enter, reduceMotion),
        ),
        exit = if (reduceMotion) exitFade else exitFade + shrinkVertically(
            animationSpec = role.animation(MotionPhase.Exit, reduceMotion),
        ),
    ) {
        content()
    }
}
