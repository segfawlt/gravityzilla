// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp

@Composable
fun OpenCodeSwitch(
    checked: Boolean,
    onCheckedChange: (Boolean) -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
) {
    Switch(
        checked = checked,
        onCheckedChange = onCheckedChange,
        modifier = modifier,
        enabled = enabled,
        colors = OpenCodeSwitchDefaults.colors(),
    )
}

@Composable
fun OpenCodeRadioIndicator(
    selected: Boolean,
    modifier: Modifier = Modifier,
) {
    val colors = OpenCodeTheme.colors
    Box(
        modifier = modifier
            .size(18.dp)
            .clip(OpenCodeShape.circle)
            .background(if (selected) colors.selection else colors.canvas)
            .border(
                width = if (selected) 0.dp else 1.5.dp,
                color = if (selected) colors.selection else colors.tertiaryText,
                shape = OpenCodeShape.circle,
            ),
        contentAlignment = Alignment.Center,
    ) {
        if (selected) {
            OpenCodeIcon(
                symbol = SFSymbol.Checkmark,
                contentDescription = null,
                size = 11.dp,
                tint = colors.onSelection,
            )
        }
    }
}

@Composable
fun <T> OpenCodeSegmentedRow(
    options: List<T>,
    selected: T,
    label: (T) -> String,
    onSelect: (T) -> Unit,
    modifier: Modifier = Modifier,
) {
    val colors = OpenCodeTheme.colors
    Row(
        modifier = modifier
            .fillMaxWidth()
            .clip(OpenCodeShape.control)
            .background(if (colors.isDark) colors.codeBand else colors.userBubble)
            .padding(3.dp),
        horizontalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        for (option in options) {
            val isSelected = option == selected
            Box(
                modifier = Modifier
                    .weight(1f)
                    .openCodeTapTarget()
                    .clip(OpenCodeShape.control)
                    .background(if (isSelected) OpenCodeSurfaces.color else colors.canvas.copy(alpha = 0f))
                    .then(if (isSelected) Modifier.openCodeHairline(OpenCodeShape.control) else Modifier)
                    .semantics {
                        role = Role.Tab
                        this.selected = isSelected
                    }
                    .clickable { onSelect(option) }
                    .padding(horizontal = 8.dp, vertical = 7.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = label(option),
                    style = OpenCodeTextStyles.footnote.copy(
                        fontWeight = if (isSelected) FontWeight.Medium else FontWeight.Normal,
                    ),
                    color = if (isSelected) colors.strongText else colors.secondaryText,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}
