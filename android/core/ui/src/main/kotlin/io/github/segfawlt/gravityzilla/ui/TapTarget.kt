// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui

import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp

/** Ensures touch targets meet Android's 48dp minimum accessibility size. */
fun Modifier.openCodeTapTarget(minSize: Dp = 48.dp): Modifier =
    defaultMinSize(minWidth = minSize, minHeight = minSize)
