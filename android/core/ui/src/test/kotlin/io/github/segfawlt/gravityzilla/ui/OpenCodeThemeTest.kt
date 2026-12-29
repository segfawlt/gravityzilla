// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class OpenCodeThemeTest {
    @Test
    fun allCuratedThemesResolveLightAndDarkWithNonZeroAlphaAndValidLuminance() {
        assertEquals(48, AppTheme.entries.size) // System + 47 curated desktop themes
        for (theme in AppTheme.entries) {
            val light = OpenCodeColors.resolve(theme, isDark = false)
            val dark = OpenCodeColors.resolve(theme, isDark = true)

            assertTrue("${theme.name} light canvas alpha", light.canvas.alpha > 0f)
            assertTrue("${theme.name} dark canvas alpha", dark.canvas.alpha > 0f)
            assertTrue("${theme.name} light text alpha", light.text.alpha > 0f)
            assertTrue("${theme.name} dark text alpha", dark.text.alpha > 0f)

            val lightLum = light.variant.canvas.relativeLuminance
            val darkLum = dark.variant.canvas.relativeLuminance
            assertTrue(
                "${theme.name} expected light canvas ($lightLum) > dark canvas ($darkLum)",
                lightLum > darkLum,
            )

            // OKLab endpoints: tone 0 == canvas, tone 1 == strongText.
            assertEquals("${theme.name} bodyText(0)", light.canvas, light.bodyText(0.0))
            assertEquals("${theme.name} bodyText(1)", light.strongText, light.bodyText(1.0))
            assertEquals("${theme.name} dark bodyText(0)", dark.canvas, dark.bodyText(0.0))
            assertEquals("${theme.name} dark bodyText(1)", dark.strongText, dark.bodyText(1.0))
        }
    }

    @Test
    fun highContrastProducesStrongerBorderAndRowDividerContrast() {
        for (theme in listOf(AppTheme.OpenCode, AppTheme.GitHub, AppTheme.TokyoNight)) {
            for (isDark in listOf(false, true)) {
                val normal = OpenCodeColors.resolve(theme, isDark = isDark, highContrast = false)
                val high = OpenCodeColors.resolve(theme, isDark = isDark, highContrast = true)
                val canvas = normal.variant.canvas
                val normalBorderContrast = ThemeRGBA(
                    normal.border.red.toDouble(),
                    normal.border.green.toDouble(),
                    normal.border.blue.toDouble(),
                    normal.border.alpha.toDouble(),
                ).contrastRatio(canvas)
                val highBorderContrast = ThemeRGBA(
                    high.border.red.toDouble(),
                    high.border.green.toDouble(),
                    high.border.blue.toDouble(),
                    high.border.alpha.toDouble(),
                ).contrastRatio(canvas)
                assertTrue(
                    "${theme.name} isDark=$isDark expected high border contrast ($highBorderContrast) >= normal ($normalBorderContrast)",
                    highBorderContrast >= normalBorderContrast,
                )
                assertNotEquals(normal.rowDivider, high.rowDivider)
            }
        }
    }

    @Test
    fun providerIconResolvesExactConsoleCanonicalAndFallbackAssets() {
        assertEquals("provider-anthropic", ProviderIcon.assetName("anthropic"))
        assertEquals("provider-openai", ProviderIcon.assetName("console-openai"))
        assertEquals("provider-google", ProviderIcon.assetName("unknown-custom", canonical = "google"))
        assertEquals("provider-synthetic", ProviderIcon.assetName("totally-unknown-provider"))
    }

    @Test
    fun systemThemeDiffAddedAndRemovedTextStayDistinctAndMeetContrastFloor() {
        for (isDark in listOf(false, true)) {
            val colors = OpenCodeColors.resolve(AppTheme.System, isDark = isDark)
            val canvas = colors.variant.canvas
            val added = ThemeRGBA(
                colors.diffAddedText.red.toDouble(),
                colors.diffAddedText.green.toDouble(),
                colors.diffAddedText.blue.toDouble(),
                colors.diffAddedText.alpha.toDouble(),
            )
            val removed = ThemeRGBA(
                colors.diffRemovedText.red.toDouble(),
                colors.diffRemovedText.green.toDouble(),
                colors.diffRemovedText.blue.toDouble(),
                colors.diffRemovedText.alpha.toDouble(),
            )
            assertNotEquals("isDark=$isDark diffAddedText must differ from diffRemovedText", colors.diffAddedText, colors.diffRemovedText)
            assertNotEquals("isDark=$isDark diffAddedText must differ from text", colors.diffAddedText, colors.text)
            assertNotEquals("isDark=$isDark diffRemovedText must differ from text", colors.diffRemovedText, colors.text)
            assertTrue(
                "isDark=$isDark diffAddedText contrast ${added.contrastRatio(canvas)} < 4.5",
                added.contrastRatio(canvas) >= 4.5,
            )
            assertTrue(
                "isDark=$isDark diffRemovedText contrast ${removed.contrastRatio(canvas)} < 4.5",
                removed.contrastRatio(canvas) >= 4.5,
            )
        }
    }
}
