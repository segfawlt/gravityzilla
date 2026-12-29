// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.app.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.app.ConnectionStatus
import io.github.segfawlt.gravityzilla.ui.AppTheme
import io.github.segfawlt.gravityzilla.ui.AppearanceColorScheme
import io.github.segfawlt.gravityzilla.ui.OpenCodeColors
import io.github.segfawlt.gravityzilla.ui.OpenCodeIcon
import io.github.segfawlt.gravityzilla.ui.OpenCodeIconSize
import io.github.segfawlt.gravityzilla.ui.OpenCodePrimaryButton
import io.github.segfawlt.gravityzilla.ui.OpenCodeRadius
import io.github.segfawlt.gravityzilla.ui.OpenCodeSearchField
import io.github.segfawlt.gravityzilla.ui.OpenCodeSecondaryButton
import io.github.segfawlt.gravityzilla.ui.OpenCodeSegmentedRow
import io.github.segfawlt.gravityzilla.ui.OpenCodeSpacing
import io.github.segfawlt.gravityzilla.ui.OpenCodeTextField
import io.github.segfawlt.gravityzilla.ui.OpenCodeTextStyles
import io.github.segfawlt.gravityzilla.ui.OpenCodeTheme
import io.github.segfawlt.gravityzilla.ui.OpenCodeTopBar
import io.github.segfawlt.gravityzilla.ui.OpenCodeTopBarBackButton
import io.github.segfawlt.gravityzilla.ui.SFSymbol
import io.github.segfawlt.gravityzilla.ui.TranscriptVerbosity
import io.github.segfawlt.gravityzilla.ui.openCodeHairline
import io.github.segfawlt.gravityzilla.ui.readableColumn

@Composable
fun SettingsView(
    serverUrl: String,
    connectionStatus: ConnectionStatus,
    connectionMessage: String?,
    appTheme: AppTheme,
    appearance: AppearanceColorScheme,
    verbosity: TranscriptVerbosity,
    onConnect: (String) -> Unit,
    onDisconnect: () -> Unit,
    onAppThemeChange: (AppTheme) -> Unit,
    onAppearanceChange: (AppearanceColorScheme) -> Unit,
    onVerbosityChange: (TranscriptVerbosity) -> Unit,
    onBack: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = OpenCodeTheme.colors
    var urlInput by remember(serverUrl) { mutableStateOf(serverUrl) }
    var themeQuery by rememberSaveable { mutableStateOf("") }
    val filteredThemes = remember(themeQuery) {
        val q = themeQuery.trim().lowercase()
        if (q.isEmpty()) AppTheme.entries else AppTheme.entries.filter { it.title.lowercase().contains(q) }
    }

    Column(
        modifier = modifier
            .fillMaxSize()
            .background(colors.canvas),
    ) {
        OpenCodeTopBar(
            title = "Settings",
            navigationIcon = { OpenCodeTopBarBackButton(onClick = onBack) },
        )

        LazyColumn(
            modifier = Modifier.fillMaxSize(),
            contentPadding = PaddingValues(horizontal = OpenCodeSpacing.s16, vertical = OpenCodeSpacing.s16),
            verticalArrangement = Arrangement.spacedBy(OpenCodeSpacing.s16),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            item(key = "connection") {
                SettingsGroupCard(title = "Tailscale Host", modifier = Modifier.readableColumn()) {
                    OpenCodeTextField(
                        value = urlInput,
                        onValueChange = { urlInput = it },
                        placeholder = "https://your-host.tailnet.ts.net:9443",
                        modifier = Modifier.fillMaxWidth(),
                    )
                    if (isConnectionErrorState(connectionStatus, connectionMessage) && !connectionMessage.isNullOrBlank()) {
                        Text(
                            text = connectionMessage,
                            style = OpenCodeTextStyles.caption2,
                            color = colors.destructive,
                        )
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        OpenCodePrimaryButton(
                            onClick = { onConnect(urlInput) },
                            enabled = urlInput.isNotBlank(),
                        ) { Text(if (connectionStatus != ConnectionStatus.DISCONNECTED) "Reconnect" else "Connect") }
                        if (connectionStatus != ConnectionStatus.DISCONNECTED) {
                            OpenCodeSecondaryButton(onClick = onDisconnect) { Text("Disconnect") }
                        }
                    }
                }
            }

            item(key = "appearance") {
                SettingsGroupCard(title = "Appearance", modifier = Modifier.readableColumn()) {
                    MiniTranscriptPreview()
                    OpenCodeSegmentedRow(
                        options = AppearanceColorScheme.entries,
                        selected = appearance,
                        onSelect = onAppearanceChange,
                        label = { it.title },
                        modifier = Modifier.fillMaxWidth(),
                    )
                    OpenCodeSegmentedRow(
                        options = TranscriptVerbosity.entries,
                        selected = verbosity,
                        onSelect = onVerbosityChange,
                        label = { it.title },
                        modifier = Modifier.fillMaxWidth(),
                    )
                    OpenCodeSearchField(
                        value = themeQuery,
                        onValueChange = { themeQuery = it },
                        placeholder = "Search 47 desktop themes plus System...",
                        modifier = Modifier.fillMaxWidth(),
                    )
                }
            }

            items(items = filteredThemes, key = { it.rawValue }) { theme ->
                val isSelected = theme == appTheme
                val preview = remember(theme, colors.isDark) {
                    OpenCodeColors.resolve(theme = theme, isDark = colors.isDark)
                }
                val shape = RoundedCornerShape(OpenCodeRadius.control)
                Row(
                    modifier = Modifier
                        .readableColumn()
                        .clip(shape)
                        .background(if (isSelected) colors.groupedCard else colors.codeBand)
                        .openCodeHairline(shape)
                        .clickable { onAppThemeChange(theme) }
                        .padding(horizontal = 12.dp, vertical = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                        Box(modifier = Modifier.size(14.dp).clip(CircleShape).background(preview.canvas))
                        Box(modifier = Modifier.size(14.dp).clip(CircleShape).background(preview.accent))
                        Box(modifier = Modifier.size(14.dp).clip(CircleShape).background(preview.diffAddedText))
                    }
                    Text(
                        text = theme.title,
                        style = OpenCodeTextStyles.subheadline,
                        color = colors.text,
                        modifier = Modifier.weight(1f),
                    )
                    if (isSelected) {
                        OpenCodeIcon(
                            symbol = SFSymbol.Checkmark,
                            contentDescription = null,
                            size = OpenCodeIconSize.Small.dp,
                            tint = colors.accent,
                        )
                    }
                }
            }

            item(key = "about") {
                SettingsGroupCard(title = "About & Licenses", modifier = Modifier.readableColumn()) {
                    Text(
                        text = "GravityZilla Android client using the OpenCode Mobile design system.",
                        style = OpenCodeTextStyles.footnote,
                        color = colors.text,
                    )
                    Text(
                        text = "UI components ported from anomalyco/opencode-mobile (MIT License). Fonts: Inter and OpenMono (SIL Open Font License 1.1).",
                        style = OpenCodeTextStyles.caption2,
                        color = colors.secondaryText,
                    )
                }
            }
        }
    }
}

@Composable
private fun SettingsGroupCard(
    title: String,
    modifier: Modifier = Modifier,
    content: @Composable () -> Unit,
) {
    val colors = OpenCodeTheme.colors
    val shape = RoundedCornerShape(OpenCodeRadius.card)
    Column(
        modifier = modifier
            .fillMaxWidth()
            .clip(shape)
            .background(colors.groupedCard)
            .openCodeHairline(shape)
            .padding(14.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Text(
            text = title,
            style = OpenCodeTextStyles.headline,
            color = colors.text,
        )
        content()
    }
}

@Composable
private fun MiniTranscriptPreview() {
    val colors = OpenCodeTheme.colors
    val shape = RoundedCornerShape(OpenCodeRadius.control)
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(colors.canvas)
            .openCodeHairline(shape)
            .padding(10.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Text(
            text = "Run tests for core:ui",
            style = OpenCodeTextStyles.caption1,
            color = colors.text,
        )
        Text(
            text = "All 10 tests passed in core:ui.",
            style = OpenCodeTextStyles.footnote.copy(fontFamily = io.github.segfawlt.gravityzilla.ui.OpenCodeFonts.monospace),
            color = colors.diffAddedText,
        )
    }
}
