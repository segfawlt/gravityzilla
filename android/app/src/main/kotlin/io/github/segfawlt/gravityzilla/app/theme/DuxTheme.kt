package io.github.segfawlt.gravityzilla.app.theme

import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

@Immutable
data class DuxSemanticColors(
    val alertGreen: Color,
    val alertAmber: Color,
    val alertRed: Color,
    val diffAddedBg: Color,
    val diffRemovedBg: Color,
    val codeSurface: Color,
    val ruleBorder: Color,
)

val LocalDuxColors = staticCompositionLocalOf {
    DuxSemanticColors(
        alertGreen = Color(0xFF4ADE80),
        alertAmber = Color(0xFFFBBF24),
        alertRed = Color(0xFFF87171),
        diffAddedBg = Color(0xFF102A1D),
        diffRemovedBg = Color(0xFF2D1418),
        codeSurface = Color(0xFF0F1117),
        ruleBorder = Color(0xFF242936),
    )
}

private val DuxDarkColorScheme = darkColorScheme(
    primary = Color(0xFFB794F4),
    onPrimary = Color(0xFF150D26),
    primaryContainer = Color(0xFF271F3D),
    onPrimaryContainer = Color(0xFFEDE4FF),
    secondary = Color(0xFF6CA8FF),
    onSecondary = Color(0xFF061B3A),
    secondaryContainer = Color(0xFF141D2B),
    onSecondaryContainer = Color(0xFFD6E6FF),
    tertiary = Color(0xFF4ADE80),
    onTertiary = Color(0xFF052914),
    background = Color(0xFF0B0C0F),
    onBackground = Color(0xFFE2E8F0),
    surface = Color(0xFF0B0C0F),
    onSurface = Color(0xFFE2E8F0),
    surfaceVariant = Color(0xFF0F1117),
    onSurfaceVariant = Color(0xFF9AA4B8),
    surfaceContainerLowest = Color(0xFF08090C),
    surfaceContainerLow = Color(0xFF0F1117),
    surfaceContainer = Color(0xFF141923),
    surfaceContainerHigh = Color(0xFF182234),
    surfaceContainerHighest = Color(0xFF202B40),
    outline = Color(0xFF242936),
    outlineVariant = Color(0xFF1B202B),
    error = Color(0xFFF87171),
    onError = Color(0xFF3B0808),
    errorContainer = Color(0xFF3A1419),
    onErrorContainer = Color(0xFFFFDAD6),
)

private val DuxLightColorScheme = lightColorScheme(
    primary = Color(0xFF5B359C),
    onPrimary = Color(0xFFFFFFFF),
    primaryContainer = Color(0xFFEADDFF),
    onPrimaryContainer = Color(0xFF22005D),
    secondary = Color(0xFF1D5BB6),
    onSecondary = Color(0xFFFFFFFF),
    secondaryContainer = Color(0xFFD8E6FF),
    onSecondaryContainer = Color(0xFF001A41),
    tertiary = Color(0xFF146C38),
    onTertiary = Color(0xFFFFFFFF),
    background = Color(0xFFF7F8FC),
    onBackground = Color(0xFF12151C),
    surface = Color(0xFFF7F8FC),
    onSurface = Color(0xFF12151C),
    surfaceVariant = Color(0xFFEBEEF5),
    onSurfaceVariant = Color(0xFF444B59),
    outline = Color(0xFFC5CBD8),
    error = Color(0xFFB3261E),
    onError = Color(0xFFFFFFFF),
)

private val DuxDarkSemantics = DuxSemanticColors(
    alertGreen = Color(0xFF4ADE80),
    alertAmber = Color(0xFFFBBF24),
    alertRed = Color(0xFFF87171),
    diffAddedBg = Color(0xFF102A1D),
    diffRemovedBg = Color(0xFF2D1418),
    codeSurface = Color(0xFF0F1117),
    ruleBorder = Color(0xFF242936),
)

private val DuxLightSemantics = DuxSemanticColors(
    alertGreen = Color(0xFF157F3D),
    alertAmber = Color(0xFFB45309),
    alertRed = Color(0xFFC81E1E),
    diffAddedBg = Color(0xFFE6F7ED),
    diffRemovedBg = Color(0xFFFDECEC),
    codeSurface = Color(0xFFEEF1F7),
    ruleBorder = Color(0xFFD2D8E4),
)

private val DuxTypography = Typography(
    titleLarge = TextStyle(
        fontWeight = FontWeight.SemiBold,
        fontSize = 20.sp,
        lineHeight = 26.sp,
    ),
    titleMedium = TextStyle(
        fontWeight = FontWeight.SemiBold,
        fontSize = 16.sp,
        lineHeight = 22.sp,
    ),
    titleSmall = TextStyle(
        fontWeight = FontWeight.Medium,
        fontSize = 14.sp,
        lineHeight = 20.sp,
    ),
    bodyLarge = TextStyle(
        fontWeight = FontWeight.Normal,
        fontSize = 15.sp,
        lineHeight = 22.sp,
    ),
    bodyMedium = TextStyle(
        fontWeight = FontWeight.Normal,
        fontSize = 14.sp,
        lineHeight = 20.sp,
    ),
    bodySmall = TextStyle(
        fontWeight = FontWeight.Normal,
        fontSize = 12.sp,
        lineHeight = 17.sp,
    ),
    labelLarge = TextStyle(
        fontWeight = FontWeight.Medium,
        fontSize = 13.sp,
        lineHeight = 18.sp,
    ),
    labelMedium = TextStyle(
        fontWeight = FontWeight.Medium,
        fontSize = 12.sp,
        lineHeight = 16.sp,
    ),
    labelSmall = TextStyle(
        fontFamily = FontFamily.Monospace,
        fontWeight = FontWeight.Medium,
        fontSize = 11.sp,
        lineHeight = 15.sp,
    ),
)

private val DuxShapes = Shapes(
    extraSmall = RoundedCornerShape(6.dp),
    small = RoundedCornerShape(10.dp),
    medium = RoundedCornerShape(14.dp),
    large = RoundedCornerShape(18.dp),
    extraLarge = RoundedCornerShape(24.dp),
)

@Composable
fun DuxTheme(
    preferDark: Boolean? = true,
    content: @Composable () -> Unit,
) {
    val useDark = preferDark ?: isSystemInDarkTheme()
    val scheme = if (useDark) DuxDarkColorScheme else DuxLightColorScheme
    val semantics = if (useDark) DuxDarkSemantics else DuxLightSemantics

    CompositionLocalProvider(LocalDuxColors provides semantics) {
        MaterialTheme(
            colorScheme = scheme,
            typography = DuxTypography,
            shapes = DuxShapes,
            content = content,
        )
    }
}
