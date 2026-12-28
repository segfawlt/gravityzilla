// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui

import androidx.compose.foundation.layout.size
import androidx.compose.material3.Icon
import androidx.compose.material3.LocalContentColor
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp

enum class OpenCodeIconSize(val dp: Dp) {
    Inline(14.dp),
    Small(16.dp),
    Medium(18.dp),
    Large(22.dp),
}

@Composable
fun OpenCodeIcon(
    symbol: SFSymbol,
    contentDescription: String?,
    modifier: Modifier = Modifier,
    size: Dp = OpenCodeIconSize.Medium.dp,
    tint: Color = LocalContentColor.current,
) {
    Icon(
        painter = painterResource(symbol.drawable),
        contentDescription = contentDescription,
        modifier = modifier.size(size),
        tint = tint,
    )
}
