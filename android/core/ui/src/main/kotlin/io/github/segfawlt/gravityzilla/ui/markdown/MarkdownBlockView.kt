// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui.markdown

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.DisableSelection
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.unit.dp
import io.github.segfawlt.gravityzilla.ui.OpenCodeColors
import io.github.segfawlt.gravityzilla.ui.OpenCodeFonts
import io.github.segfawlt.gravityzilla.ui.OpenCodeIcon
import io.github.segfawlt.gravityzilla.ui.OpenCodeShape
import io.github.segfawlt.gravityzilla.ui.OpenCodeTextStyles
import io.github.segfawlt.gravityzilla.ui.OpenCodeTheme
import io.github.segfawlt.gravityzilla.ui.SFSymbol
import io.github.segfawlt.gravityzilla.ui.openCodeHairline
import io.github.segfawlt.gravityzilla.ui.openCodeTapTarget

private fun isSafeLinkScheme(url: String): Boolean {
    val lower = url.trim().lowercase()
    return lower.startsWith("http://") || lower.startsWith("https://") || lower.startsWith("mailto:")
}

internal fun InlineText.toAnnotatedString(
    colors: OpenCodeColors,
    allowLinks: Boolean = true,
): AnnotatedString =
    buildAnnotatedString {
        for (run in runs) {
            val start = length
            append(run.text)
            val end = length
            if (run.code) {
                addStyle(
                    SpanStyle(
                        fontFamily = OpenCodeFonts.monospace,
                        background = colors.inlineCodeFill,
                        color = colors.strongText,
                    ),
                    start,
                    end,
                )
            } else {
                val style = SpanStyle(
                    fontWeight = if (run.bold) FontWeight.SemiBold else null,
                    fontStyle = if (run.italic) FontStyle.Italic else null,
                    textDecoration = when {
                        run.strikethrough && run.link != null -> TextDecoration.combine(
                            listOf(TextDecoration.LineThrough, TextDecoration.Underline),
                        )
                        run.strikethrough -> TextDecoration.LineThrough
                        run.link != null -> TextDecoration.Underline
                        else -> null
                    },
                    color = if (run.link != null) colors.link else androidx.compose.ui.graphics.Color.Unspecified,
                )
                addStyle(style, start, end)
                val href = run.link
                if (allowLinks && href != null && isSafeLinkScheme(href)) {
                    addLink(LinkAnnotation.Url(href), start, end)
                }
            }
        }
    }

@Composable
fun MarkdownBlocksView(
    text: String,
    modifier: Modifier = Modifier,
    isStreaming: Boolean = false,
    bodyStyle: TextStyle = OpenCodeTextStyles.body,
) {
    val blocks = rememberMarkdownBlocks(text = text, isStreaming = isStreaming)
    SelectionContainer(modifier = modifier) {
        Column(
            verticalArrangement = Arrangement.spacedBy(8.dp),
            modifier = Modifier.fillMaxWidth(),
        ) {
            val classCounts = HashMap<Class<out OpenCodeMarkdownBlock>, Int>()
            for (block in blocks) {
                val cls = block::class.java
                val occ = classCounts.getOrDefault(cls, 0)
                classCounts[cls] = occ + 1
                key(cls, occ) {
                    MarkdownBlockView(block = block, bodyStyle = bodyStyle)
                }
            }
        }
    }
}

@Composable
fun MarkdownBlockView(
    block: OpenCodeMarkdownBlock,
    modifier: Modifier = Modifier,
    bodyStyle: TextStyle = OpenCodeTextStyles.body,
) {
    val colors = OpenCodeTheme.colors
    when (block) {
        is OpenCodeMarkdownBlock.Heading -> {
            val style = when (block.level) {
                1 -> OpenCodeTextStyles.title2
                2 -> OpenCodeTextStyles.title3
                3 -> OpenCodeTextStyles.headline
                else -> OpenCodeTextStyles.subheadline.copy(fontWeight = FontWeight.SemiBold)
            }
            Text(
                text = block.content.toAnnotatedString(colors),
                style = style,
                color = colors.strongText,
                modifier = modifier.fillMaxWidth().padding(top = 4.dp),
            )
        }

        is OpenCodeMarkdownBlock.Paragraph -> {
            Text(
                text = block.content.toAnnotatedString(colors),
                style = bodyStyle,
                color = colors.defaultBodyText,
                modifier = modifier.fillMaxWidth(),
            )
        }

        is OpenCodeMarkdownBlock.CodeBlock -> {
            val tokens = remember(block.code, block.language) {
                SyntaxHighlighter.tokens(block.code, block.language)
            }
            val palette = SyntaxHighlighter.Palette.current
            val annotated = remember(block.code, tokens, palette) {
                SyntaxHighlighter.annotated(block.code, tokens, palette)
            }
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
                        text = block.language ?: "text",
                        style = OpenCodeTextStyles.caption2.copy(
                            fontFamily = OpenCodeFonts.monospace,
                            fontWeight = FontWeight.Medium,
                        ),
                        color = colors.secondaryText,
                    )
                    CodeCopyButton(text = block.code)
                }
                HorizontalDivider(thickness = 1.dp, color = colors.rowDivider)
                Text(
                    text = annotated,
                    style = OpenCodeTextStyles.footnote.copy(fontFamily = OpenCodeFonts.monospace),
                    color = colors.text,
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState())
                        .padding(horizontal = 10.dp, vertical = 8.dp),
                )
            }
        }

        is OpenCodeMarkdownBlock.MermaidBlock -> {
            MermaidDiagramView(source = block.source, modifier = modifier)
        }

        is OpenCodeMarkdownBlock.BlockQuote -> {
            Row(
                modifier = modifier
                    .fillMaxWidth()
                    .height(IntrinsicSize.Min),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Box(
                    modifier = Modifier
                        .width(2.5.dp)
                        .fillMaxHeight()
                        .background(colors.border),
                )
                Column(
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                    modifier = Modifier.weight(1f),
                ) {
                    for (inner in block.blocks) {
                        MarkdownBlockView(
                            block = inner,
                            bodyStyle = bodyStyle.copy(color = colors.secondaryText),
                        )
                    }
                }
            }
        }

        is OpenCodeMarkdownBlock.BulletList -> {
            Column(
                verticalArrangement = Arrangement.spacedBy(4.dp),
                modifier = modifier.fillMaxWidth(),
            ) {
                for (item in block.items) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(start = (item.indent * 12).dp),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.Top,
                    ) {
                        if (item.checked != null) {
                            OpenCodeIcon(
                                symbol = if (item.checked) SFSymbol.CheckmarkCircleFill else SFSymbol.Circle,
                                contentDescription = if (item.checked) "Completed" else "Incomplete",
                                size = 15.dp,
                                tint = if (item.checked) colors.selection else colors.tertiaryText,
                                modifier = Modifier.padding(top = 4.dp),
                            )
                        } else {
                            Text(
                                text = item.marker,
                                style = bodyStyle,
                                color = colors.secondaryText,
                            )
                        }
                        Text(
                            text = item.content.toAnnotatedString(colors),
                            style = bodyStyle,
                            color = colors.defaultBodyText,
                            modifier = Modifier.weight(1f),
                        )
                    }
                }
            }
        }

        is OpenCodeMarkdownBlock.OrderedList -> {
            Column(
                verticalArrangement = Arrangement.spacedBy(4.dp),
                modifier = modifier.fillMaxWidth(),
            ) {
                for (item in block.items) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(start = (item.indent * 12).dp),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.Top,
                    ) {
                        Text(
                            text = item.marker,
                            style = bodyStyle.copy(fontFeatureSettings = "tnum"),
                            color = colors.secondaryText,
                        )
                        Text(
                            text = item.content.toAnnotatedString(colors),
                            style = bodyStyle,
                            color = colors.defaultBodyText,
                            modifier = Modifier.weight(1f),
                        )
                    }
                }
            }
        }

        is OpenCodeMarkdownBlock.Table -> {
            MarkdownTable(table = block, modifier = modifier)
        }

        is OpenCodeMarkdownBlock.DetailsBlock -> {
            val hasBody = block.blocks.isNotEmpty()
            var expanded by remember(block.defaultOpen) {
                mutableStateOf(block.defaultOpen)
            }
            Column(modifier = modifier.fillMaxWidth()) {
                val headerModifier = if (hasBody) {
                    Modifier
                        .fillMaxWidth()
                        .openCodeTapTarget()
                        .semantics(mergeDescendants = true) {
                            role = Role.Button
                            stateDescription = if (expanded) "Expanded" else "Collapsed"
                        }
                        .clickable { expanded = !expanded }
                        .padding(vertical = 4.dp)
                } else {
                    Modifier
                        .fillMaxWidth()
                        .padding(vertical = 4.dp)
                }
                DisableSelection {
                    Row(
                        modifier = headerModifier,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        if (hasBody) {
                            OpenCodeIcon(
                                symbol = if (expanded) SFSymbol.ChevronDown else SFSymbol.ChevronRight,
                                contentDescription = null,
                                size = 12.dp,
                                tint = colors.secondaryText,
                            )
                        }
                        Text(
                            text = block.summary.toAnnotatedString(colors, allowLinks = false),
                            style = OpenCodeTextStyles.subheadline.copy(fontWeight = FontWeight.Medium),
                            color = colors.secondaryText,
                        )
                    }
                }
                if (hasBody) {
                    AnimatedVisibility(visible = expanded) {
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(top = 4.dp)
                                .height(IntrinsicSize.Min),
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            Box(
                                modifier = Modifier
                                    .width(2.dp)
                                    .fillMaxHeight()
                                    .background(colors.border),
                            )
                            Column(
                                verticalArrangement = Arrangement.spacedBy(8.dp),
                                modifier = Modifier.weight(1f),
                            ) {
                                val innerCounts = HashMap<Class<out OpenCodeMarkdownBlock>, Int>()
                                for (inner in block.blocks) {
                                    val cls = inner::class.java
                                    val occ = innerCounts.getOrDefault(cls, 0)
                                    innerCounts[cls] = occ + 1
                                    key(cls, occ) {
                                        MarkdownBlockView(block = inner, bodyStyle = bodyStyle)
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        OpenCodeMarkdownBlock.ThematicBreak -> {
            HorizontalDivider(
                thickness = 1.dp,
                color = colors.rowDivider,
                modifier = modifier.padding(vertical = 4.dp),
            )
        }
    }
}
