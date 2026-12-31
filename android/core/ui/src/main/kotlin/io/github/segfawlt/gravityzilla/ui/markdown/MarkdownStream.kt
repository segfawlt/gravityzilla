// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui.markdown

import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember

@Composable
fun rememberMarkdownBlocks(
    text: String,
    isStreaming: Boolean = false,
): List<OpenCodeMarkdownBlock> = remember(text, isStreaming) {
    if (isStreaming) {
        OpenCodeMarkdownParser.parseStreaming(text)
    } else {
        OpenCodeMarkdownBlock.parse(text)
    }
}
