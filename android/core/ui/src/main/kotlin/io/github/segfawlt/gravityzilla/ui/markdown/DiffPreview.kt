// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui.markdown

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextDirection
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.ui.OpenCodeFonts
import io.github.segfawlt.gravityzilla.ui.OpenCodeTextStyles
import io.github.segfawlt.gravityzilla.ui.OpenCodeTheme

@Composable
fun DiffPreview(
    lines: List<DiffPreviewLines.Line>,
    modifier: Modifier = Modifier,
    wraps: Boolean = false,
) {
    val colors = OpenCodeTheme.colors
    CompositionLocalProvider(LocalLayoutDirection provides LayoutDirection.Ltr) {
        Column(modifier) {
            for (line in lines) {
                val (foreground, fill) = when (line.kind) {
                    DiffPreviewLines.Kind.Added -> colors.diffAddedText to colors.diffAddedFill
                    DiffPreviewLines.Kind.Removed -> colors.diffRemovedText to colors.diffRemovedFill
                    DiffPreviewLines.Kind.Context -> colors.text to Color.Transparent
                    DiffPreviewLines.Kind.Hunk -> colors.secondaryText to Color.Transparent
                }
                val body = line.text.drop(1)
                val spoken = when (line.kind) {
                    DiffPreviewLines.Kind.Added -> "Added: $body"
                    DiffPreviewLines.Kind.Removed -> "Removed: $body"
                    DiffPreviewLines.Kind.Context, DiffPreviewLines.Kind.Hunk -> body
                }
                Text(
                    text = line.text.ifEmpty { " " },
                    style = OpenCodeTextStyles.footnote.copy(
                        fontFamily = OpenCodeFonts.monospace,
                        textDirection = TextDirection.Ltr,
                    ),
                    color = foreground,
                    maxLines = if (wraps) Int.MAX_VALUE else 1,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier
                        .fillMaxWidth()
                        .background(fill)
                        .padding(horizontal = 6.dp)
                        .semantics { contentDescription = spoken },
                )
            }
        }
    }
}

object DiffPreviewLines {
    enum class Kind { Added, Removed, Context, Hunk }

    data class Line(val kind: Kind, val text: String)

    fun parse(patch: String, limit: Int = 60): List<Line> = lines(patch, limit)

    fun lines(patch: String, limit: Int = 60): List<Line> {
        val result = mutableListOf<Line>()
        for (line in patch.split("\n")) {
            if (line.startsWith("Index:") || line.startsWith("===") || line.startsWith("---") || line.startsWith("+++") || line.startsWith("\\")) {
                continue
            }
            val kind = when {
                line.startsWith("@@") -> Kind.Hunk
                line.startsWith("+") -> Kind.Added
                line.startsWith("-") -> Kind.Removed
                else -> Kind.Context
            }
            if (kind == Kind.Context && line.isEmpty() && result.isEmpty()) continue
            result += Line(kind, line)
            if (result.size == limit) break
        }
        while (result.lastOrNull()?.let { it.kind == Kind.Context && it.text.isEmpty() } == true) {
            result.removeAt(result.lastIndex)
        }
        return result
    }

    fun count(patch: String): Int {
        var total = 0
        var leadingEmpty = true
        var trailingEmpty = 0
        for (line in patch.split("\n")) {
            if (line.startsWith("Index:") || line.startsWith("===") || line.startsWith("---") || line.startsWith("+++") || line.startsWith("\\")) {
                continue
            }
            val isHunk = line.startsWith("@@")
            val isChange = line.startsWith("+") || line.startsWith("-")
            if (!isHunk && !isChange && line.isEmpty()) {
                if (leadingEmpty) continue
                trailingEmpty++
                continue
            }
            leadingEmpty = false
            total += trailingEmpty + 1
            trailingEmpty = 0
        }
        return total
    }

    fun replacement(old: String, new: String): List<Line> {
        val oldLines = if (old.isEmpty()) emptyList() else old.split("\n")
        val newLines = if (new.isEmpty()) emptyList() else new.split("\n")
        var start = 0
        while (start < oldLines.size && start < newLines.size && oldLines[start] == newLines[start]) start += 1
        var end = 0
        while (end < oldLines.size - start && end < newLines.size - start && oldLines[oldLines.size - 1 - end] == newLines[newLines.size - 1 - end]) end += 1
        val result = mutableListOf<Line>()
        for (line in oldLines.subList(0, start)) result += Line(Kind.Context, " $line")
        for (line in oldLines.subList(start, oldLines.size - end)) result += Line(Kind.Removed, "-$line")
        for (line in newLines.subList(start, newLines.size - end)) result += Line(Kind.Added, "+$line")
        for (line in oldLines.subList(oldLines.size - end, oldLines.size)) result += Line(Kind.Context, " $line")
        return result
    }
}
