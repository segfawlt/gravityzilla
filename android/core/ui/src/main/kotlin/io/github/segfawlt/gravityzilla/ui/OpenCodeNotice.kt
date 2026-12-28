// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp

@Composable
fun OpenCodeNotice(
    text: String,
    modifier: Modifier = Modifier,
    symbol: SFSymbol = SFSymbol.InfoCircle,
    tint: Color = Color.Unspecified,
    action: (@Composable () -> Unit)? = null,
) {
    val colors = OpenCodeTheme.colors
    val effectiveTint = if (tint != Color.Unspecified) tint else colors.secondaryText
    Row(
        modifier = modifier
            .fillMaxWidth()
            .clip(OpenCodeShape.panel)
            .background(OpenCodeSurfaces.color)
            .openCodeHairline(OpenCodeShape.panel)
            .padding(horizontal = 12.dp, vertical = 10.dp),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        OpenCodeIcon(symbol = symbol, contentDescription = null, size = 16.dp, tint = effectiveTint)
        Text(
            text = text,
            style = OpenCodeTextStyles.footnote,
            color = colors.text,
            modifier = Modifier.weight(1f),
        )
        if (action != null) action()
    }
}

@Composable
fun OpenCodeErrorText(
    message: String,
    modifier: Modifier = Modifier,
) {
    Text(
        text = message,
        style = OpenCodeTextStyles.footnote,
        color = OpenCodeTheme.colors.danger,
        modifier = modifier,
    )
}

@Composable
fun OpenCodeContentUnavailable(
    title: String,
    message: String,
    modifier: Modifier = Modifier,
    symbol: SFSymbol = SFSymbol.Sparkles,
    actionLabel: String? = null,
    onAction: (() -> Unit)? = null,
) {
    val colors = OpenCodeTheme.colors
    Column(
        modifier = modifier
            .fillMaxWidth()
            .padding(horizontal = 28.dp, vertical = 36.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        OpenCodeIcon(symbol = symbol, contentDescription = null, size = 28.dp, tint = colors.tertiaryText)
        Spacer(Modifier.height(12.dp))
        Text(
            text = title,
            style = OpenCodeTextStyles.headline.copy(fontWeight = FontWeight.Medium),
            color = colors.strongText,
            textAlign = TextAlign.Center,
        )
        Spacer(Modifier.height(6.dp))
        Text(
            text = message,
            style = OpenCodeTextStyles.subheadline,
            color = colors.secondaryText,
            textAlign = TextAlign.Center,
        )
        if (actionLabel != null && onAction != null) {
            Spacer(Modifier.height(16.dp))
            OpenCodeSecondaryButton(onClick = onAction) {
                Text(actionLabel)
            }
        }
    }
}
