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
import androidx.compose.foundation.layout.offset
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
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.ui.OpenCodeFonts
import io.github.segfawlt.gravityzilla.ui.OpenCodeShape
import io.github.segfawlt.gravityzilla.ui.OpenCodeTextStyles
import io.github.segfawlt.gravityzilla.ui.OpenCodeTheme
import io.github.segfawlt.gravityzilla.ui.openCodeHairline

internal data class SimpleMermaidNode(val id: String, val label: String)
internal data class SimpleMermaidEdge(val from: String, val to: String, val label: String?)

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
            val indexById = remember(nodes) { nodes.withIndex().associate { (i, n) -> n.id to i } }
            val backEdgeCount = remember(edges, indexById) {
                edges.count { e ->
                    val fi = indexById[e.from] ?: return@count false
                    val ti = indexById[e.to] ?: return@count false
                    fi >= ti
                }
            }
            val hasLabels = remember(edges) { edges.any { !it.label.isNullOrBlank() } }
            val diagramSummary = remember(nodes, edges) {
                val nodeNames = nodes.joinToString(", ") { it.label }
                val edgeNames = edges.joinToString("; ") { e ->
                    if (!e.label.isNullOrBlank()) "${e.from} to ${e.to} (${e.label})" else "${e.from} to ${e.to}"
                }
                if (edgeNames.isNotEmpty()) {
                    "Mermaid diagram with nodes $nodeNames and edges $edgeNames"
                } else {
                    "Mermaid diagram with nodes $nodeNames"
                }
            }
            val boxW = 136.dp
            val boxH = 42.dp
            val gap = 48.dp
            val topPad = if (hasLabels) 20.dp else 8.dp
            val backTrackHeight = if (backEdgeCount > 0) (backEdgeCount * 22 + 12).dp else 0.dp
            val canvasHeight = topPad + boxH + 16.dp + backTrackHeight
            val totalWidth = ((boxW + gap) * nodes.size + 16.dp).coerceAtLeast(240.dp)
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .semantics(mergeDescendants = true) { contentDescription = diagramSummary }
                    .horizontalScroll(rememberScrollState())
                    .padding(horizontal = 10.dp, vertical = 12.dp),
            ) {
                Canvas(
                    modifier = Modifier
                        .width(totalWidth)
                        .height(canvasHeight),
                ) {
                    val bw = boxW.toPx()
                    val bh = boxH.toPx()
                    val g = gap.toPx()
                    val topY = topPad.toPx()
                    val strokeColor = colors.border
                    val accentColor = colors.accent
                    val nodePositions = HashMap<String, Offset>()

                    nodes.forEachIndexed { idx, node ->
                        val x = 8.dp.toPx() + idx * (bw + g)
                        val y = topY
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

                    var backIdx = 0
                    for (edge in edges) {
                        val fi = indexById[edge.from] ?: continue
                        val ti = indexById[edge.to] ?: continue
                        val a = nodePositions[edge.from] ?: continue
                        val b = nodePositions[edge.to] ?: continue
                        if (fi < ti) {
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
                        } else {
                            backIdx++
                            val trackY = topY + bh + (backIdx * 20).dp.toPx()
                            val startX = if (fi == ti) a.x + bw * 0.7f else a.x + bw / 2f
                            val endX = if (fi == ti) a.x + bw * 0.3f else b.x + bw / 2f
                            val startY = a.y + bh
                            val endY = b.y + bh
                            val path = Path().apply {
                                moveTo(startX, startY)
                                lineTo(startX, trackY)
                                lineTo(endX, trackY)
                                lineTo(endX, endY)
                            }
                            drawPath(path, accentColor, style = Stroke(width = 1.5.dp.toPx()))
                            val arrow = Path().apply {
                                moveTo(endX, endY)
                                lineTo(endX - 4.dp.toPx(), endY + 6.dp.toPx())
                                lineTo(endX + 4.dp.toPx(), endY + 6.dp.toPx())
                                close()
                            }
                            drawPath(arrow, accentColor)
                        }
                    }
                }
                Row(
                    horizontalArrangement = Arrangement.spacedBy(gap),
                    modifier = Modifier.padding(start = 8.dp, top = topPad),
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
                var labelBackIdx = 0
                for (edge in edges) {
                    val fi = indexById[edge.from] ?: continue
                    val ti = indexById[edge.to] ?: continue
                    val labelText = edge.label?.takeIf { it.isNotBlank() }
                    if (fi >= ti) {
                        labelBackIdx++
                    }
                    if (labelText == null) continue
                    val xMidDp = if (fi < ti) {
                        8.dp + (boxW + gap) * fi + boxW + gap / 2 - 20.dp
                    } else {
                        val ax = 8.dp + (boxW + gap) * fi + boxW / 2
                        val bx = 8.dp + (boxW + gap) * ti + boxW / 2
                        (ax + bx) / 2 - 20.dp
                    }
                    val yOffsetDp = if (fi < ti) {
                        topPad + boxH / 2 - 18.dp
                    } else {
                        topPad + boxH + (labelBackIdx * 20).dp - 12.dp
                    }
                    Text(
                        text = labelText,
                        style = OpenCodeTextStyles.caption2.copy(fontFamily = OpenCodeFonts.monospace),
                        color = colors.secondaryText,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier
                            .offset(x = xMidDp, y = yOffsetDp)
                            .background(colors.codeBand)
                            .padding(horizontal = 3.dp),
                    )
                }
            }
        }
    }
}

internal fun parseSimpleMermaid(source: String): Pair<List<SimpleMermaidNode>, List<SimpleMermaidEdge>> {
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
