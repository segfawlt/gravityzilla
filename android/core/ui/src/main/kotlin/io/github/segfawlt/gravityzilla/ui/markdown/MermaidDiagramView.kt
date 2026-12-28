// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui.markdown

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.ui.OpenCodeFonts
import io.github.segfawlt.gravityzilla.ui.OpenCodeShape
import io.github.segfawlt.gravityzilla.ui.OpenCodeTextStyles
import io.github.segfawlt.gravityzilla.ui.OpenCodeTheme
import io.github.segfawlt.gravityzilla.ui.openCodeHairline

private data class SimpleMermaidNode(val id: String, val label: String)
private data class SimpleMermaidEdge(val from: String, val to: String, val label: String?)

/**
 * Lightweight native Compose Canvas Mermaid flowchart/sequence renderer.
 * Falls back cleanly to syntax-highlighted source when a diagram is unsupported.
 */
@Composable
fun MermaidDiagramView(
    source: String,
    modifier: Modifier = Modifier,
) {
    val colors = OpenCodeTheme.colors
    val parsed = remember(source) { parseSimpleMermaid(source) }

    Column(
        modifier = modifier
            .fillMaxWidth()
            .clip(OpenCodeShape.card)
            .background(colors.codeBand)
            .openCodeHairline(OpenCodeShape.card),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 10.dp, vertical = 6.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = "mermaid",
                style = OpenCodeTextStyles.caption2.copy(
                    fontFamily = OpenCodeFonts.monospace,
                    fontWeight = FontWeight.Medium,
                ),
                color = colors.secondaryText,
            )
            CodeCopyButton(text = source)
        }

        if (parsed.first.isEmpty()) {
            Text(
                text = source,
                style = OpenCodeTextStyles.footnote.copy(fontFamily = OpenCodeFonts.monospace),
                color = colors.text,
                modifier = Modifier
                    .horizontalScroll(rememberScrollState())
                    .padding(horizontal = 10.dp, vertical = 8.dp),
            )
        } else {
            val (nodes, edges) = parsed
            val boxW = 136.dp
            val boxH = 42.dp
            val gap = 32.dp
            val totalWidth = ((boxW + gap) * nodes.size + 16.dp).coerceAtLeast(240.dp)
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState())
                    .padding(horizontal = 10.dp, vertical = 12.dp),
            ) {
                Canvas(
                    modifier = Modifier
                        .width(totalWidth)
                        .height(boxH + 28.dp),
                ) {
                    val bw = boxW.toPx()
                    val bh = boxH.toPx()
                    val g = gap.toPx()
                    val strokeColor = colors.border
                    val accentColor = colors.accent
                    val nodePositions = HashMap<String, Offset>()

                    nodes.forEachIndexed { idx, node ->
                        val x = 8.dp.toPx() + idx * (bw + g)
                        val y = 8.dp.toPx()
                        nodePositions[node.id] = Offset(x, y)
                        drawRoundRect(
                            color = colors.canvas,
                            topLeft = Offset(x, y),
                            size = Size(bw, bh),
                            cornerRadius = CornerRadius(6.dp.toPx()),
                        )
                        drawRoundRect(
                            color = strokeColor,
                            topLeft = Offset(x, y),
                            size = Size(bw, bh),
                            cornerRadius = CornerRadius(6.dp.toPx()),
                            style = Stroke(width = 1.dp.toPx()),
                        )
                    }

                    for (edge in edges) {
                        val a = nodePositions[edge.from] ?: continue
                        val b = nodePositions[edge.to] ?: continue
                        val start = Offset(a.x + bw, a.y + bh / 2f)
                        val end = Offset(b.x, b.y + bh / 2f)
                        drawLine(accentColor, start, end, strokeWidth = 1.5.dp.toPx())
                        val arrow = Path().apply {
                            moveTo(end.x, end.y)
                            lineTo(end.x - 6.dp.toPx(), end.y - 4.dp.toPx())
                            lineTo(end.x - 6.dp.toPx(), end.y + 4.dp.toPx())
                            close()
                        }
                        drawPath(arrow, accentColor)
                    }
                }
                Row(
                    horizontalArrangement = Arrangement.spacedBy(gap),
                    modifier = Modifier.padding(start = 8.dp, top = 8.dp),
                ) {
                    for (node in nodes) {
                        Box(
                            modifier = Modifier
                                .width(boxW)
                                .height(boxH)
                                .padding(horizontal = 8.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            Text(
                                text = node.label,
                                style = OpenCodeTextStyles.caption2.copy(
                                    fontFamily = OpenCodeFonts.monospace,
                                    fontWeight = FontWeight.Medium,
                                ),
                                color = colors.text,
                                maxLines = 2,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                }
            }
        }
    }
}

private fun parseSimpleMermaid(source: String): Pair<List<SimpleMermaidNode>, List<SimpleMermaidEdge>> {
    val nodeMap = LinkedHashMap<String, SimpleMermaidNode>()
    val edges = ArrayList<SimpleMermaidEdge>()
    val arrowRegex = Regex("""^\s*([A-Za-z0-9_]+)(?:\[([^\]]+)\])?\s*(?:-->|->|==>|-.->)\s*(?:\|([^|]+)\|)?\s*([A-Za-z0-9_]+)(?:\[([^\]]+)\])?""")

    for (raw in source.lines()) {
        val line = raw.trim()
        if (line.isEmpty() || line.startsWith("%%") || line.startsWith("graph ") || line.startsWith("flowchart ")) {
            continue
        }
        val m = arrowRegex.find(line) ?: continue
        val fromId = m.groupValues[1]
        val fromLabel = m.groupValues[2].ifBlank { fromId }
        val edgeLabel = m.groupValues[3].takeIf { it.isNotBlank() }
        val toId = m.groupValues[4]
        val toLabel = m.groupValues[5].ifBlank { toId }
        nodeMap.putIfAbsent(fromId, SimpleMermaidNode(fromId, fromLabel))
        nodeMap.putIfAbsent(toId, SimpleMermaidNode(toId, toLabel))
        edges += SimpleMermaidEdge(fromId, toId, edgeLabel)
    }
    return nodeMap.values.toList() to edges
}
