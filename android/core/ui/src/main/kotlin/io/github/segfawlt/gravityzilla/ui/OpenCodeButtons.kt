// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.ProvideTextStyle
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.ui.motion.motionPressable

enum class OpenCodeIconButtonStyle {
    Plain,
    Hairline,
    Tinted,
}

@Composable
fun OpenCodePrimaryButton(
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    destructive: Boolean = false,
    contentPadding: PaddingValues = PaddingValues(horizontal = 16.dp, vertical = 10.dp),
    content: @Composable RowScope.() -> Unit,
) {
    val colors = OpenCodeTheme.colors
    val interactionSource = remember { MutableInteractionSource() }
    val bg = when {
        destructive -> colors.destructive
        else -> colors.sendButtonBackground
    }
    val fg = when {
        destructive -> Color.White
        else -> colors.sendButtonForeground
    }
    val shape = OpenCodeShape.control
    Row(
        modifier = modifier
            .defaultMinSize(minHeight = 48.dp)
            .alpha(if (enabled) 1f else 0.45f)
            .motionPressable(interactionSource)
            .clip(shape)
            .background(bg)
            .clickable(
                enabled = enabled,
                role = Role.Button,
                interactionSource = interactionSource,
                indication = null,
                onClick = onClick,
            )
            .padding(contentPadding),
        horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.CenterHorizontally),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        CompositionLocalProvider(LocalContentColor provides fg) {
            ProvideTextStyle(OpenCodeTextStyles.subheadline.copy(fontWeight = FontWeight.Medium, color = fg)) {
                content()
            }
        }
    }
}

@Composable
fun OpenCodeSecondaryButton(
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    contentPadding: PaddingValues = PaddingValues(horizontal = 14.dp, vertical = 9.dp),
    content: @Composable RowScope.() -> Unit,
) {
    val colors = OpenCodeTheme.colors
    val interactionSource = remember { MutableInteractionSource() }
    val shape = OpenCodeShape.control
    Row(
        modifier = modifier
            .defaultMinSize(minHeight = 48.dp)
            .alpha(if (enabled) 1f else 0.45f)
            .motionPressable(interactionSource)
            .clip(shape)
            .background(OpenCodeSurfaces.color)
            .openCodeHairline(shape)
            .clickable(
                enabled = enabled,
                role = Role.Button,
                interactionSource = interactionSource,
                indication = null,
                onClick = onClick,
            )
            .padding(contentPadding),
        horizontalArrangement = Arrangement.spacedBy(6.dp, Alignment.CenterHorizontally),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        CompositionLocalProvider(LocalContentColor provides colors.text) {
            ProvideTextStyle(OpenCodeTextStyles.subheadline.copy(fontWeight = FontWeight.Medium, color = colors.text)) {
                content()
            }
        }
    }
}

@Composable
fun OpenCodeIconButton(
    symbol: SFSymbol,
    contentDescription: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    style: OpenCodeIconButtonStyle = OpenCodeIconButtonStyle.Plain,
    size: Dp = 36.dp,
    iconSize: Dp = OpenCodeIconSize.Medium.dp,
    tint: Color = Color.Unspecified,
) {
    val colors = OpenCodeTheme.colors
    val interactionSource = remember { MutableInteractionSource() }
    val shape = OpenCodeShape.control
    val resolvedTint = if (tint != Color.Unspecified) tint else colors.text
    val bg = when (style) {
        OpenCodeIconButtonStyle.Plain -> Color.Transparent
        OpenCodeIconButtonStyle.Hairline -> OpenCodeSurfaces.color
        OpenCodeIconButtonStyle.Tinted -> colors.userBubble
    }
    Box(
        modifier = modifier
            .openCodeTapTarget()
            .size(size)
            .alpha(if (enabled) 1f else 0.4f)
            .motionPressable(interactionSource)
            .clip(shape)
            .background(bg)
            .then(if (style == OpenCodeIconButtonStyle.Hairline) Modifier.openCodeHairline(shape) else Modifier)
            .clickable(
                enabled = enabled,
                role = Role.Button,
                interactionSource = interactionSource,
                indication = null,
                onClick = onClick,
            ),
        contentAlignment = Alignment.Center,
    ) {
        OpenCodeIcon(
            symbol = symbol,
            contentDescription = contentDescription,
            size = iconSize,
            tint = resolvedTint,
        )
    }
}
