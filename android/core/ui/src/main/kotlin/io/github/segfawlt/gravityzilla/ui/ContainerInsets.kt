// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui

import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.widthIn
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.Dp

fun Modifier.readableColumn(maxWidth: Dp = OpenCodeSpacing.readableColumnWidth): Modifier =
    widthIn(max = maxWidth).fillMaxWidth()
