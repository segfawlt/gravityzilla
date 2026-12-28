// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui.markdown

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.ui.OpenCodeShape
import io.github.segfawlt.gravityzilla.ui.OpenCodeTextStyles
import io.github.segfawlt.gravityzilla.ui.OpenCodeTheme

@Composable
fun MarkdownTable(
    table: OpenCodeMarkdownBlock.Table,
    modifier: Modifier = Modifier,
) {
    val colors = OpenCodeTheme.colors
    val colCount = maxOf(table.headers.size, table.rows.maxOfOrNull { it.size } ?: 0)
    if (colCount == 0) return

    Column(
        modifier = modifier
            .fillMaxWidth()
            .horizontalScroll(rememberScrollState())
            .clip(OpenCodeShape.control)
            .border(1.dp, colors.border, OpenCodeShape.control),
    ) {
        Row(
            modifier = Modifier
                .background(colors.codeBand)
                .width(IntrinsicSize.Max),
        ) {
            for (c in 0 until colCount) {
                val cell = table.headers.getOrNull(c) ?: InlineText.Empty
                val align = when (table.alignments.getOrNull(c) ?: TableAlignment.Left) {
                    TableAlignment.Left -> TextAlign.Start
                    TableAlignment.Center -> TextAlign.Center
                    TableAlignment.Right -> TextAlign.End
                }
                Text(
                    text = cell.toAnnotatedString(colors),
                    style = OpenCodeTextStyles.footnote.copy(
                        fontWeight = FontWeight.SemiBold,
                        textAlign = align,
                    ),
                    color = colors.strongText,
                    modifier = Modifier
                        .width(132.dp)
                        .padding(horizontal = 10.dp, vertical = 7.dp),
                )
            }
        }
        table.rows.forEachIndexed { rIdx, row ->
            HorizontalDivider(thickness = 1.dp, color = colors.rowDivider)
            Row(
                modifier = Modifier
                    .background(if (rIdx % 2 == 1) colors.codeBand.copy(alpha = 0.45f) else colors.canvas)
                    .width(IntrinsicSize.Max),
            ) {
                for (c in 0 until colCount) {
                    val cell = row.getOrNull(c) ?: InlineText.Empty
                    val align = when (table.alignments.getOrNull(c) ?: TableAlignment.Left) {
                        TableAlignment.Left -> TextAlign.Start
                        TableAlignment.Center -> TextAlign.Center
                        TableAlignment.Right -> TextAlign.End
                    }
                    Text(
                        text = cell.toAnnotatedString(colors),
                        style = OpenCodeTextStyles.footnote.copy(textAlign = align),
                        color = colors.defaultBodyText,
                        modifier = Modifier
                            .width(132.dp)
                            .padding(horizontal = 10.dp, vertical = 7.dp),
                    )
                }
            }
        }
    }
}
