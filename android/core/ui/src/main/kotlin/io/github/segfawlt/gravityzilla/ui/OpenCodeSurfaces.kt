// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.border
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ProvideTextStyle
import androidx.compose.material3.SwitchColors
import androidx.compose.material3.SwitchDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.ReadOnlyComposable
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.DialogProperties

object OpenCodeSurfaces {
    val dialogShape: Shape = RoundedCornerShape(OpenCodeRadius.panel)
    val popoverShape: Shape = RoundedCornerShape(OpenCodeRadius.card)
    val hairline: Dp = 1.dp
    val raisedShadow: Dp = 1.5.dp
    val popoverShadow: Dp = 4.dp

    val color: Color
        @Composable @ReadOnlyComposable get() = OpenCodeTheme.colors.floating

    val neutralFill: Color
        @Composable @ReadOnlyComposable get() = MaterialTheme.colorScheme.surfaceContainerHighest

    val commandFill: Color
        @Composable @ReadOnlyComposable get() = OpenCodeTheme.colors.let {
            if (it.isDark) it.userBubble else it.variant.surfaceStrong.color
        }

    val border: BorderStroke
        @Composable @ReadOnlyComposable get() = BorderStroke(hairline, OpenCodeTheme.colors.border)
}

val OpenCodeColors.floating: Color
    get() = when {
        !isDark -> canvas
        theme == AppTheme.System -> codeBand.copy(alpha = 1f)
        else -> variant.darkFloatingFill().color
    }

internal fun ThemeVariant.darkFloatingFill(): ThemeRGBA =
    codeBand.composited(canvas).mixedInOklab(userBubble.composited(canvas), 0.35)

@Composable
fun Modifier.openCodeHairline(shape: Shape): Modifier =
    border(OpenCodeSurfaces.hairline, OpenCodeTheme.colors.border, shape)

@Composable
fun OpenCodeAlertDialog(
    onDismissRequest: () -> Unit,
    confirmButton: @Composable () -> Unit,
    modifier: Modifier = Modifier,
    dismissButton: (@Composable () -> Unit)? = null,
    icon: (@Composable () -> Unit)? = null,
    title: (@Composable () -> Unit)? = null,
    text: (@Composable () -> Unit)? = null,
    properties: DialogProperties = DialogProperties(),
) {
    val shape = OpenCodeSurfaces.dialogShape
    AlertDialog(
        onDismissRequest = onDismissRequest,
        confirmButton = confirmButton,
        modifier = modifier.openCodeHairline(shape),
        dismissButton = dismissButton,
        icon = icon,
        title = title?.let { content -> { ProvideTextStyle(OpenCodeTextStyles.headline) { content() } } },
        text = text?.let { content -> { ProvideTextStyle(OpenCodeTextStyles.subheadline) { content() } } },
        shape = shape,
        containerColor = OpenCodeSurfaces.color,
        tonalElevation = 0.dp,
        properties = properties,
    )
}

object OpenCodeSwitchDefaults {
    @Composable
    fun colors(): SwitchColors {
        val colors = OpenCodeTheme.colors
        if (colors.theme == AppTheme.System) return SwitchDefaults.colors()
        return SwitchDefaults.colors(
            checkedThumbColor = colors.onSelection,
            checkedTrackColor = colors.selection,
            uncheckedThumbColor = colors.tertiaryText,
            uncheckedBorderColor = colors.tertiaryText,
            uncheckedIconColor = MaterialTheme.colorScheme.surfaceContainerHighest,
        )
    }
}
