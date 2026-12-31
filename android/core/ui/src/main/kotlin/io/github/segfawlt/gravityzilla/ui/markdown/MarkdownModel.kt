// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui.markdown

/**
 * Pure-Kotlin inline markdown representation used by both block parsing and Compose rendering.
 */
data class InlineRun(
    val text: String,
    val bold: Boolean = false,
    val italic: Boolean = false,
    val strikethrough: Boolean = false,
    val code: Boolean = false,
    val link: String? = null,
)

data class InlineText(
    val runs: List<InlineRun>,
) {
    val plainText: String get() = runs.joinToString(separator = "") { it.text }
    val isEmpty: Boolean get() = runs.isEmpty() || runs.all { it.text.isEmpty() }

    companion object {
        val Empty = InlineText(emptyList())
        fun plain(text: String): InlineText =
            if (text.isEmpty()) Empty else InlineText(listOf(InlineRun(text)))
    }
}

enum class TableAlignment { Left, Center, Right }

sealed interface OpenCodeMarkdownBlock {
    data class Heading(val level: Int, val content: InlineText) : OpenCodeMarkdownBlock
    data class Paragraph(val content: InlineText) : OpenCodeMarkdownBlock
    data class CodeBlock(val language: String?, val code: String) : OpenCodeMarkdownBlock
    data class MermaidBlock(val source: String) : OpenCodeMarkdownBlock
    data class BlockQuote(val blocks: List<OpenCodeMarkdownBlock>) : OpenCodeMarkdownBlock
    data class ListItem(
        val marker: String,
        val content: InlineText,
        val checked: Boolean? = null,
        val indent: Int = 0,
    )
    data class BulletList(val items: List<ListItem>) : OpenCodeMarkdownBlock
    data class OrderedList(val items: List<ListItem>) : OpenCodeMarkdownBlock
    data class Table(
        val headers: List<InlineText>,
        val alignments: List<TableAlignment>,
        val rows: List<List<InlineText>>,
    ) : OpenCodeMarkdownBlock
    data class DetailsBlock(
        val summary: InlineText,
        val blocks: List<OpenCodeMarkdownBlock>,
        val defaultOpen: Boolean = false,
    ) : OpenCodeMarkdownBlock
    data object ThematicBreak : OpenCodeMarkdownBlock

    companion object {
        fun parse(markdown: String): List<OpenCodeMarkdownBlock> =
            OpenCodeMarkdownParser.parse(markdown)
    }
}
