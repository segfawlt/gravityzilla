// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.app.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.ui.OpenCodeIcon
import io.github.segfawlt.gravityzilla.ui.OpenCodeIconSize
import io.github.segfawlt.gravityzilla.ui.OpenCodeRadius
import io.github.segfawlt.gravityzilla.ui.OpenCodeTextStyles
import io.github.segfawlt.gravityzilla.ui.OpenCodeTheme
import io.github.segfawlt.gravityzilla.ui.SFSymbol
import io.github.segfawlt.gravityzilla.ui.openCodeHairline
import io.github.segfawlt.gravityzilla.ui.openCodeTapTarget

@Composable
fun BackgroundWorkPanel(
    slice: OpenCodeBackgroundWorkSlice,
    expanded: Boolean,
    onToggleExpanded: () -> Unit,
    modifier: Modifier = Modifier,
) {
    if (slice.totalCount == 0) return

    val colors = OpenCodeTheme.colors
    val shape = RoundedCornerShape(OpenCodeRadius.card)

    Column(
        modifier = modifier
            .fillMaxWidth()
            .clip(shape)
            .background(colors.codeBand)
            .openCodeHairline(shape),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .openCodeTapTarget()
                .semantics(mergeDescendants = true) {
                    role = Role.Button
                    stateDescription = if (expanded) "Expanded" else "Collapsed"
                }
                .clickable { onToggleExpanded() }
                .padding(horizontal = 12.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (slice.runningCount > 0) {
                CircularProgressIndicator(
                    modifier = Modifier.size(12.dp),
                    strokeWidth = 1.5.dp,
                    color = colors.accent,
                )
            } else {
                OpenCodeIcon(
                    symbol = SFSymbol.AppleTerminal,
                    contentDescription = null,
                    size = OpenCodeIconSize.Small.dp,
                    tint = colors.secondaryText,
                )
            }
            Text(
                text = if (slice.runningCount > 0) {
                    "Background work (${slice.runningCount} running / ${slice.totalCount})"
                } else {
                    "Background work (${slice.totalCount})"
                },
                style = OpenCodeTextStyles.caption1,
                color = colors.text,
                modifier = Modifier.weight(1f),
            )
            OpenCodeIcon(
                symbol = if (expanded) SFSymbol.ChevronDown else SFSymbol.ChevronUp,
                contentDescription = null,
                size = OpenCodeIconSize.Small.dp,
                tint = colors.secondaryText,
            )
        }

        AnimatedVisibility(visible = expanded) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(start = 12.dp, end = 12.dp, bottom = 10.dp),
                verticalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                slice.bgTasks.forEach { task ->
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Box(
                            modifier = Modifier
                                .size(7.dp)
                                .clip(CircleShape)
                                .background(if (task.running) colors.accent else colors.diffAddedText),
                        )
                        Text(
                            text = task.description.ifBlank { task.id },
                            style = OpenCodeTextStyles.footnote.copy(fontFamily = io.github.segfawlt.gravityzilla.ui.OpenCodeFonts.monospace),
                            color = colors.text,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f),
                        )
                        Text(
                            text = if (task.running) "Running" else "Done",
                            style = OpenCodeTextStyles.caption2,
                            color = colors.secondaryText,
                        )
                    }
                }
                slice.subagents.forEach { sub ->
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Box(
                            modifier = Modifier
                                .size(7.dp)
                                .clip(CircleShape)
                                .background(
                                    when {
                                        sub.running -> colors.accent
                                        sub.done -> colors.diffAddedText
                                        else -> colors.secondaryText
                                    },
                                ),
                        )
                        Text(
                            text = sub.title.ifBlank { sub.cid },
                            style = OpenCodeTextStyles.footnote,
                            color = colors.text,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f),
                        )
                        Text(
                            text = "${sub.stepsCount} steps",
                            style = OpenCodeTextStyles.caption2,
                            color = colors.secondaryText,
                        )
                    }
                }
            }
        }
    }
}
