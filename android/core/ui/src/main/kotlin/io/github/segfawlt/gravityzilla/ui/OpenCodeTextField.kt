// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.unit.dp

@Composable
fun OpenCodeTextField(
    value: String,
    onValueChange: (String) -> Unit,
    modifier: Modifier = Modifier,
    placeholder: String = "",
    singleLine: Boolean = true,
    enabled: Boolean = true,
    textStyle: TextStyle = OpenCodeTextStyles.subheadline,
    keyboardOptions: KeyboardOptions = KeyboardOptions.Default,
    keyboardActions: KeyboardActions = KeyboardActions.Default,
    leading: (@Composable () -> Unit)? = null,
    trailing: (@Composable () -> Unit)? = null,
) {
    val colors = OpenCodeTheme.colors
    var focused by remember { mutableStateOf(false) }
    val shape = OpenCodeShape.control
    val borderColor = if (focused) colors.focusRing else colors.border
    val borderWidth = if (focused) 1.5.dp else OpenCodeSurfaces.hairline

    Row(
        modifier = modifier
            .fillMaxWidth()
            .clip(shape)
            .background(if (colors.isDark) colors.codeBand else colors.canvas)
            .border(borderWidth, borderColor, shape)
            .padding(horizontal = 12.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (leading != null) {
            leading()
            androidx.compose.foundation.layout.Spacer(Modifier.padding(start = 8.dp))
        }
        Box(modifier = Modifier.weight(1f)) {
            if (value.isEmpty() && placeholder.isNotEmpty()) {
                Text(
                    text = placeholder,
                    style = textStyle,
                    color = colors.tertiaryText,
                )
            }
            BasicTextField(
                value = value,
                onValueChange = onValueChange,
                enabled = enabled,
                singleLine = singleLine,
                textStyle = textStyle.copy(color = colors.text),
                cursorBrush = SolidColor(colors.focusRing),
                keyboardOptions = keyboardOptions,
                keyboardActions = keyboardActions,
                modifier = Modifier
                    .fillMaxWidth()
                    .onFocusChanged { focused = it.isFocused },
            )
        }
        if (trailing != null) {
            androidx.compose.foundation.layout.Spacer(Modifier.padding(start = 6.dp))
            trailing()
        }
    }
}

@Composable
fun OpenCodeSearchField(
    value: String,
    onValueChange: (String) -> Unit,
    modifier: Modifier = Modifier,
    placeholder: String = "Search",
) {
    val colors = OpenCodeTheme.colors
    OpenCodeTextField(
        value = value,
        onValueChange = onValueChange,
        modifier = modifier,
        placeholder = placeholder,
        singleLine = true,
        leading = {
            OpenCodeIcon(
                symbol = SFSymbol.Magnifyingglass,
                contentDescription = null,
                size = 15.dp,
                tint = colors.secondaryText,
            )
        },
        trailing = if (value.isNotEmpty()) {
            {
                OpenCodeIconButton(
                    symbol = SFSymbol.XmarkCircleFill,
                    contentDescription = "Clear search",
                    onClick = { onValueChange("") },
                    size = 22.dp,
                    iconSize = 15.dp,
                    tint = colors.tertiaryText,
                )
            }
        } else {
            null
        },
    )
}
