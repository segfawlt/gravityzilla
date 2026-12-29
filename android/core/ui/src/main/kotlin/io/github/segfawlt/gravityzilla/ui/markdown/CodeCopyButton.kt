// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui.markdown

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.ui.OpenCodeIcon
import io.github.segfawlt.gravityzilla.ui.OpenCodeShape
import io.github.segfawlt.gravityzilla.ui.OpenCodeTextStyles
import io.github.segfawlt.gravityzilla.ui.OpenCodeTheme
import io.github.segfawlt.gravityzilla.ui.SFSymbol
import io.github.segfawlt.gravityzilla.ui.openCodeTapTarget
import kotlinx.coroutines.delay

@Composable
fun CodeCopyButton(
    text: String,
    modifier: Modifier = Modifier,
) {
    val clipboard = LocalClipboardManager.current
    val colors = OpenCodeTheme.colors
    var copied by remember { mutableStateOf(false) }

    LaunchedEffect(copied) {
        if (copied) {
            delay(1600L)
            copied = false
        }
    }

    Row(
        modifier = modifier
            .openCodeTapTarget()
            .clip(OpenCodeShape.control)
            .semantics(mergeDescendants = true) { role = Role.Button }
            .clickable {
                runCatching { clipboard.setText(AnnotatedString(text)) }
                    .onSuccess { copied = true }
            }
            .padding(horizontal = 6.dp, vertical = 3.dp),
        horizontalArrangement = Arrangement.spacedBy(4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        OpenCodeIcon(
            symbol = if (copied) SFSymbol.Checkmark else SFSymbol.DocOnDoc,
            contentDescription = if (copied) "Copied" else "Copy code",
            size = 13.dp,
            tint = if (copied) colors.accent else colors.secondaryText,
        )
        Text(
            text = if (copied) "Copied" else "Copy",
            style = OpenCodeTextStyles.caption2,
            color = if (copied) colors.accent else colors.secondaryText,
        )
    }
}
