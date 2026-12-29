// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui

import androidx.compose.material3.ColorScheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import kotlin.math.abs

/**
 * Semantic colours for one theme, mode, and contrast state.
 * Read via `OpenCodeTheme.colors`.
 */
@Immutable
class OpenCodeColors(
    val theme: AppTheme,
    val isDark: Boolean,
    val highContrast: Boolean,
    val strongBorders: Boolean,
    val variant: ThemeVariant,
    val canvas: Color,
    val groupedCanvas: Color,
    val groupedCard: Color,
    val codeBand: Color,
    val userBubble: Color,
    val inlineCodeFill: Color,
    val text: Color,
    val strongText: Color,
    val secondaryText: Color,
    val tertiaryText: Color,
    val defaultBodyText: Color,
    val border: Color,
    val accent: Color,
    val sendButtonBackground: Color,
    val sendButtonForeground: Color,
    val link: Color,
    val signal: Color,
    val selection: Color,
    val onSelection: Color,
    val focusRing: Color,
    val rowDivider: Color,
    val syntaxKeyword: Color,
    val syntaxString: Color,
    val syntaxNumber: Color,
    val syntaxComment: Color,
    val syntaxType: Color,
    val diffAddedFill: Color,
    val diffRemovedFill: Color,
    val diffAddedText: Color,
    val diffRemovedText: Color,
    val destructive: Color,
    val danger: Color,
    val warning: Color,
    private val bodyTextResolver: (Double) -> Color,
) {
    /** Prose at [tone] (`0..1`) between canvas and text, mixed in OKLab. */
    fun bodyText(tone: Double): Color = when {
        tone <= 0.0 -> canvas
        tone >= 0.999 -> strongText
        abs(tone - 0.92) < 0.0005 -> defaultBodyText
        else -> bodyTextResolver(tone)
    }

    companion object {
        fun resolve(
            theme: AppTheme,
            isDark: Boolean,
            highContrast: Boolean = false,
            strongBorders: Boolean = highContrast,
        ): OpenCodeColors {
            val v = ThemePalette.definition(theme).variant(isDark)
            val system = theme == AppTheme.System
            val label = v.text
            val text = if (!system && highContrast) v.textStrong else v.text
            val bodyResolver: (Double) -> Color = { tone ->
                when {
                    tone <= 0.0 -> v.canvas.color
                    system -> if (highContrast || tone >= 0.999) label.color else label.withAlpha(tone).color
                    highContrast || tone >= 0.999 -> (if (highContrast) v.textStrong else v.text).color
                    abs(tone - 0.92) < 0.0005 -> v.bodyText.color
                    else -> v.canvas.mixedInOklab(v.text, tone).color
                }
            }
            return OpenCodeColors(
                theme = theme,
                isDark = isDark,
                highContrast = highContrast,
                strongBorders = strongBorders || highContrast,
                variant = v,
                canvas = v.canvas.color,
                groupedCanvas = (if (isDark) v.canvas else v.canvasWeak).color,
                groupedCard = when {
                    !isDark -> v.canvas
                    !system && highContrast -> v.surfaceStrong
                    else -> v.userBubble
                }.color,
                codeBand = if (system) label.withAlpha(if (isDark) 0.035 else 0.025).color else v.codeBand.color,
                userBubble = (if (!system && highContrast) v.surfaceStrong else v.userBubble).color,
                inlineCodeFill = if (system) SystemColors.tertiarySystemFill(isDark).color else v.surfaceStrong.color,
                text = text.color,
                strongText = (if (system) label else v.textStrong).color,
                secondaryText = (if (!system && highContrast) v.text else v.textWeak).color,
                tertiaryText = (if (!system && highContrast) v.textWeak else v.textTertiary).color,
                defaultBodyText = bodyResolver(0.92),
                border = (if ((!system && highContrast) || strongBorders) v.borderStrong else v.border).color,
                accent = v.accent.color,
                sendButtonBackground = (if (system) label else v.accent).color,
                sendButtonForeground = (if (system) v.canvas else v.accent.highContrastForeground).color,
                link = v.link.color,
                signal = v.link.color,
                selection = when {
                    theme == AppTheme.OpenCode -> DesktopAccent.bgAccent
                    system -> v.link.color
                    else -> v.accent.color
                },
                onSelection = if (theme == AppTheme.OpenCode || system) Color.White else v.accent.highContrastForeground.color,
                focusRing = when {
                    theme == AppTheme.OpenCode -> DesktopAccent.borderFocus
                    system -> v.link.color
                    else -> v.accent.color
                },
                rowDivider = when {
                    (!system && highContrast) || strongBorders -> v.borderStrong.color
                    isDark -> DesktopAccent.borderBaseDark
                    else -> DesktopAccent.borderBaseLight
                },
                syntaxKeyword = v.syntaxKeyword.color,
                syntaxString = v.syntaxString.color,
                syntaxNumber = v.syntaxNumber.color,
                syntaxComment = v.syntaxComment.color,
                syntaxType = v.syntaxType.color,
                diffAddedFill = (if (system) SystemColors.green(isDark).withAlpha(0.16) else v.glassDiffAddedFill).color,
                diffRemovedFill = (if (system) SystemColors.red(isDark).withAlpha(0.14) else v.glassDiffRemovedFill).color,
                diffAddedText = (if (system) (if (isDark) ThemeRGBA(0.30, 0.85, 0.45) else ThemeRGBA(0.082, 0.478, 0.224)) else v.diffAddedText).color,
                diffRemovedText = (if (system) (if (isDark) ThemeRGBA(1.0, 0.45, 0.40) else ThemeRGBA(0.769, 0.141, 0.141)) else v.diffRemovedText).color,
                destructive = SystemColors.red(isDark).color,
                danger = (if (system) SystemColors.red(isDark) else v.diffRemovedText).color,
                warning = SystemColors.orange(isDark).color,
                bodyTextResolver = bodyResolver,
            )
        }
    }
}

internal object DesktopAccent {
    val bgAccent = Color(0xFF3B5CF6)
    val borderFocus = Color(0xFF7698FD)
    val borderBaseLight = Color(0x1A000000)
    val borderBaseDark = Color(0x1AFFFFFF)
}

internal object SystemColors {
    fun red(isDark: Boolean) = if (isDark) ThemeRGBA(1.0, 0.2706, 0.2275) else ThemeRGBA(1.0, 0.2314, 0.1882)
    fun orange(isDark: Boolean) = if (isDark) ThemeRGBA(1.0, 0.6235, 0.0392) else ThemeRGBA(1.0, 0.5843, 0.0)
    fun green(isDark: Boolean) = if (isDark) ThemeRGBA(0.1882, 0.8196, 0.3451) else ThemeRGBA(0.2039, 0.7804, 0.349)
    fun tertiarySystemFill(isDark: Boolean) = ThemeRGBA(0.4627, 0.4627, 0.502, if (isDark) 0.24 else 0.12)
}

fun OpenCodeColors.toColorScheme(): ColorScheme {
    val v = variant
    val canvas = v.canvas
    val system = theme == AppTheme.System
    val accent = v.accent
    val strong = if (system) v.text else v.textStrong
    val textRgba = if (!system && highContrast) v.textStrong else v.text
    val secondary = (if (!system && highContrast) v.text else v.textWeak).composited(canvas)
    val outline = v.borderStrong.composited(canvas)
    val outlineVariant = (if ((!system && highContrast) || strongBorders) v.borderStrong else v.border).composited(canvas)
    val error = if (system) SystemColors.red(isDark) else v.diffRemovedText
    val container = v.canvasWeak.mixedInOklab(v.userBubble, 0.5)
    val floatingSurface = if (isDark) v.darkFloatingFill() else canvas
    val primaryContainer = canvas.mixedInOklab(accent, 0.22)
    val errorContainer = (if (system) SystemColors.red(isDark).withAlpha(0.14) else v.glassDiffRemovedFill).composited(canvas)
    val surfaceBright = if (isDark) v.surfaceStrong else canvas
    val surfaceDim = if (isDark) canvas else v.canvasWeak
    val white = ThemeRGBA(1.0, 1.0, 1.0)
    val base = if (isDark) darkColorScheme() else lightColorScheme()
    return base.copy(
        primary = accent.color,
        onPrimary = (if (system) white else accent.highContrastForeground).color,
        primaryContainer = primaryContainer.color,
        onPrimaryContainer = strong.color,
        inversePrimary = accent.mixedInOklab(canvas.highContrastForeground, 0.35).color,
        secondary = secondary.color,
        onSecondary = canvas.color,
        secondaryContainer = v.surfaceStrong.color,
        onSecondaryContainer = textRgba.color,
        tertiary = v.link.color,
        onTertiary = (if (system) white else v.link.highContrastForeground).color,
        tertiaryContainer = canvas.mixedInOklab(v.link, 0.22).color,
        onTertiaryContainer = strong.color,
        background = canvas.color,
        onBackground = textRgba.color,
        surface = canvas.color,
        onSurface = textRgba.color,
        surfaceVariant = v.userBubble.color,
        onSurfaceVariant = secondary.color,
        surfaceTint = Color.Transparent,
        inverseSurface = v.text.color,
        inverseOnSurface = canvas.color,
        error = error.color,
        onError = (if (system) white else error.highContrastForeground).color,
        errorContainer = errorContainer.color,
        onErrorContainer = textRgba.color,
        outline = outline.color,
        outlineVariant = outlineVariant.color,
        surfaceBright = surfaceBright.color,
        surfaceDim = surfaceDim.color,
        surfaceContainer = (if (system) container else floatingSurface).color,
        surfaceContainerHigh = v.userBubble.color,
        surfaceContainerHighest = v.surfaceStrong.color,
        surfaceContainerLow = (if (system) v.canvasWeak else floatingSurface).color,
        surfaceContainerLowest = canvas.color,
        scrim = Color.Black,
    )
}

val LocalOpenCodeColors = staticCompositionLocalOf { OpenCodeColors.resolve(AppTheme.OpenCode, isDark = false) }

fun Color.highContrastForeground(): Color =
    ThemeRGBA(red.toDouble(), green.toDouble(), blue.toDouble()).highContrastForeground.color
