// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui.markdown

/**
 * Pure-Kotlin block parser covering headings, fenced code (and Mermaid), GFM pipe tables,
 * bullet/ordered/task lists, blockquotes, thematic breaks, and paragraphs.
 */
object OpenCodeMarkdownParser {
    fun parse(markdown: String): List<OpenCodeMarkdownBlock> {
        if (markdown.isEmpty()) return emptyList()
        val lines = markdown.replace("\r\n", "\n").replace('\r', '\n').split('\n')
        return parseLines(lines)
    }

    private fun parseLines(lines: List<String>): List<OpenCodeMarkdownBlock> {
        val out = ArrayList<OpenCodeMarkdownBlock>()
        var i = 0
        while (i < lines.size) {
            val line = lines[i]
            val trimmed = line.trim()
            if (trimmed.isEmpty()) {
                i++
                continue
            }

            // Fenced code block (``` or ~~~).
            val fence = matchFence(trimmed)
            if (fence != null) {
                val (fenceChar, fenceLen, info) = fence
                val codeLines = ArrayList<String>()
                i++
                while (i < lines.size) {
                    val closeTrim = lines[i].trim()
                    if (isClosingFence(closeTrim, fenceChar, fenceLen)) {
                        i++
                        break
                    }
                    codeLines += lines[i]
                    i++
                }
                val code = codeLines.joinToString("\n")
                val lang = info.trim().split(Regex("\\s+")).firstOrNull()?.takeIf { it.isNotEmpty() }
                if (lang != null && lang.equals("mermaid", ignoreCase = true)) {
                    out += OpenCodeMarkdownBlock.MermaidBlock(code)
                } else {
                    out += OpenCodeMarkdownBlock.CodeBlock(lang, code)
                }
                continue
            }

            // Thematic break.
            if (isThematicBreak(trimmed)) {
                out += OpenCodeMarkdownBlock.ThematicBreak
                i++
                continue
            }

            // ATX Heading (# .. ######).
            val heading = matchHeading(trimmed)
            if (heading != null) {
                out += OpenCodeMarkdownBlock.Heading(heading.first, InlineMarkdownParser.parse(heading.second))
                i++
                continue
            }

            // Blockquote.
            if (trimmed.startsWith(">")) {
                val quoteLines = ArrayList<String>()
                while (i < lines.size && lines[i].trim().startsWith(">")) {
                    val q = lines[i].trim().removePrefix(">")
                    quoteLines += if (q.startsWith(" ")) q.substring(1) else q
                    i++
                }
                out += OpenCodeMarkdownBlock.BlockQuote(parseLines(quoteLines))
                continue
            }

            // GFM Pipe table.
            if (trimmed.contains('|') && i + 1 < lines.size && isTableSeparator(lines[i + 1].trim())) {
                val headers = splitTableRow(trimmed).map { InlineMarkdownParser.parse(it) }
                val alignments = parseTableAlignments(lines[i + 1].trim())
                i += 2
                val rows = ArrayList<List<InlineText>>()
                while (i < lines.size) {
                    val rowTrim = lines[i].trim()
                    if (rowTrim.isEmpty() || !rowTrim.contains('|')) break
                    rows += splitTableRow(rowTrim).map { InlineMarkdownParser.parse(it) }
                    i++
                }
                out += OpenCodeMarkdownBlock.Table(headers, alignments, rows)
                continue
            }

            // Bullet / task list.
            val bullet = matchBulletItem(line)
            if (bullet != null) {
                val items = ArrayList<OpenCodeMarkdownBlock.ListItem>()
                while (i < lines.size) {
                    val item = matchBulletItem(lines[i]) ?: break
                    items += item
                    i++
                }
                out += OpenCodeMarkdownBlock.BulletList(items)
                continue
            }

            // Ordered list.
            val ordered = matchOrderedItem(line)
            if (ordered != null) {
                val items = ArrayList<OpenCodeMarkdownBlock.ListItem>()
                while (i < lines.size) {
                    val item = matchOrderedItem(lines[i]) ?: break
                    items += item
                    i++
                }
                out += OpenCodeMarkdownBlock.OrderedList(items)
                continue
            }

            // Paragraph.
            val paraLines = ArrayList<String>()
            while (i < lines.size) {
                val cur = lines[i]
                val curTrim = cur.trim()
                if (curTrim.isEmpty()) break
                if (paraLines.isNotEmpty() && (
                        matchFence(curTrim) != null ||
                            isThematicBreak(curTrim) ||
                            matchHeading(curTrim) != null ||
                            curTrim.startsWith(">") ||
                            matchBulletItem(cur) != null ||
                            matchOrderedItem(cur) != null ||
                            (curTrim.contains('|') && i + 1 < lines.size && isTableSeparator(lines[i + 1].trim()))
                        )
                ) {
                    break
                }
                paraLines += curTrim
                i++
            }
            out += OpenCodeMarkdownBlock.Paragraph(InlineMarkdownParser.parse(paraLines.joinToString("\n")))
        }
        return out
    }

    private fun matchFence(trimmed: String): Triple<Char, Int, String>? {
        if (trimmed.length < 3) return null
        val ch = trimmed[0]
        if (ch != '`' && ch != '~') return null
        var len = 0
        while (len < trimmed.length && trimmed[len] == ch) len++
        if (len < 3) return null
        val info = trimmed.substring(len)
        if (ch == '`' && info.contains('`')) return null
        return Triple(ch, len, info)
    }

    private fun isClosingFence(trimmed: String, ch: Char, minLen: Int): Boolean {
        if (trimmed.length < minLen || trimmed[0] != ch) return false
        var len = 0
        while (len < trimmed.length && trimmed[len] == ch) len++
        return len >= minLen && trimmed.substring(len).all { it == ' ' || it == '\t' }
    }

    private fun isThematicBreak(trimmed: String): Boolean {
        val ch = trimmed.firstOrNull() ?: return false
        if (ch != '-' && ch != '*' && ch != '_') return false
        var count = 0
        for (c in trimmed) {
            when (c) {
                ch -> count++
                ' ', '\t' -> Unit
                else -> return false
            }
        }
        return count >= 3
    }

    private fun matchHeading(trimmed: String): Pair<Int, String>? {
        var hashes = 0
        while (hashes < trimmed.length && trimmed[hashes] == '#') hashes++
        if (hashes !in 1..6) return null
        if (hashes < trimmed.length && trimmed[hashes] != ' ' && trimmed[hashes] != '\t') return null
        val text = trimmed.substring(hashes).trim().trimEnd('#').trim()
        return hashes to text
    }

    private fun matchBulletItem(line: String): OpenCodeMarkdownBlock.ListItem? {
        val indentSpaces = line.takeWhile { it == ' ' || it == '\t' }.sumOf { if (it == '\t') 2L else 1L }.toInt()
        val rest = line.trimStart()
        if (rest.length < 2) return null
        val bullet = rest[0]
        if ((bullet != '-' && bullet != '*' && bullet != '+' && bullet != '•') || rest[1] != ' ') return null
        val after = rest.substring(2)
        val (checked, contentText) = parseTaskPrefix(after)
        return OpenCodeMarkdownBlock.ListItem(
            marker = "•",
            content = InlineMarkdownParser.parse(contentText),
            checked = checked,
            indent = indentSpaces / 2,
        )
    }

    private fun matchOrderedItem(line: String): OpenCodeMarkdownBlock.ListItem? {
        val indentSpaces = line.takeWhile { it == ' ' || it == '\t' }.sumOf { if (it == '\t') 2L else 1L }.toInt()
        val rest = line.trimStart()
        var digits = 0
        while (digits < rest.length && rest[digits].isDigit()) digits++
        if (digits == 0 || digits + 1 >= rest.length) return null
        val sep = rest[digits]
        if ((sep != '.' && sep != ')') || rest[digits + 1] != ' ') return null
        val marker = rest.substring(0, digits + 1)
        val after = rest.substring(digits + 2)
        val (checked, contentText) = parseTaskPrefix(after)
        return OpenCodeMarkdownBlock.ListItem(
            marker = marker,
            content = InlineMarkdownParser.parse(contentText),
            checked = checked,
            indent = indentSpaces / 2,
        )
    }

    private fun parseTaskPrefix(text: String): Pair<Boolean?, String> = when {
        text.startsWith("[x] ", ignoreCase = true) -> true to text.substring(4)
        text.startsWith("[ ] ") -> false to text.substring(4)
        else -> null to text
    }

    private fun isTableSeparator(trimmed: String): Boolean {
        if (!trimmed.contains('-')) return false
        val cells = splitTableRow(trimmed)
        if (cells.isEmpty()) return false
        return cells.all { cell ->
            val t = cell.trim().removePrefix(":").removeSuffix(":")
            t.isNotEmpty() && t.all { it == '-' }
        }
    }

    private fun parseTableAlignments(trimmed: String): List<TableAlignment> =
        splitTableRow(trimmed).map { cell ->
            val t = cell.trim()
            when {
                t.startsWith(":") && t.endsWith(":") -> TableAlignment.Center
                t.endsWith(":") -> TableAlignment.Right
                else -> TableAlignment.Left
            }
        }

    private fun splitTableRow(trimmed: String): List<String> {
        var s = trimmed
        if (s.startsWith("|")) s = s.substring(1)
        if (s.endsWith("|") && !s.endsWith("\\|")) s = s.substring(0, s.length - 1)
        val cells = ArrayList<String>()
        val cur = StringBuilder()
        var i = 0
        while (i < s.length) {
            val c = s[i]
            if (c == '\\' && i + 1 < s.length && s[i + 1] == '|') {
                cur.append('|')
                i += 2
            } else if (c == '|') {
                cells += cur.toString().trim()
                cur.setLength(0)
                i++
            } else {
                cur.append(c)
                i++
            }
        }
        cells += cur.toString().trim()
        return cells
    }
}
