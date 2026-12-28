// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.ReadOnlyComposable
import androidx.compose.runtime.remember
import androidx.compose.ui.platform.LocalContext
import io.github.segfawlt.gravityzilla.ui.motion.LocalOpenCodeMotion
import io.github.segfawlt.gravityzilla.ui.motion.rememberReduceMotion

object OpenCodeTheme {
    val colors: OpenCodeColors
        @Composable @ReadOnlyComposable get() = LocalOpenCodeColors.current

    val reduceMotion: Boolean
        @Composable @ReadOnlyComposable get() = LocalOpenCodeMotion.current
}

/**
 * Root theme wrapper providing [OpenCodeColors], [OpenCodeTypography], [OpenCodeShapes],
 * and [LocalOpenCodeMotion] without Material tonal elevation.
 */
@Composable
fun OpenCodeTheme(
    theme: AppTheme = AppTheme.OpenCode,
    appearance: AppearanceColorScheme = AppearanceColorScheme.System,
    highContrast: Boolean = false,
    strongBorders: Boolean = highContrast,
    useDynamicSystemColors: Boolean = false,
    content: @Composable () -> Unit,
) {
    val systemIsDark = isSystemInDarkTheme()
    val isDark = appearance.resolveIsDark(systemIsDark)
    val reduceMotion = rememberReduceMotion()
    val context = LocalContext.current

    val colors = remember(theme, isDark, highContrast, strongBorders) {
        OpenCodeColors.resolve(
            theme = theme,
            isDark = isDark,
            highContrast = highContrast,
            strongBorders = strongBorders,
        )
    }

    val colorScheme = remember(colors, theme, isDark, useDynamicSystemColors, context) {
        if (theme == AppTheme.System && useDynamicSystemColors) {
            resolveDynamicColorScheme(context, isDark) ?: colors.toColorScheme()
        } else {
            colors.toColorScheme()
        }
    }

    CompositionLocalProvider(
        LocalOpenCodeColors provides colors,
        LocalOpenCodeMotion provides reduceMotion,
    ) {
        MaterialTheme(
            colorScheme = colorScheme,
            shapes = OpenCodeShapes,
            typography = OpenCodeTypography,
            content = content,
        )
    }
}
