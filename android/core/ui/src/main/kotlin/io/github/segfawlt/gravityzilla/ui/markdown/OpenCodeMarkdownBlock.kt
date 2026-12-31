// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui.markdown

/**
 * Strips ANSI CSI/OSC/DCS/SOS/PM/APC escape sequences and C0/C1 control characters
 * while preserving newlines and tabs.
 */
fun stripAnsiAndControls(raw: String): String {
    var needsStrip = false
    for (ch in raw) {
        if ((ch < ' ' && ch != '\n' && ch != '\t') || ch in '\u007F'..'\u009F') {
            needsStrip = true
            break
        }
    }
    if (!needsStrip) return raw

    val len = raw.length
    val out = StringBuilder(len)
    var i = 0

    fun skipCsi() {
        while (i < len && raw[i] in '\u0020'..'\u003F') i++
        if (i < len && raw[i] in '\u0040'..'\u007E') i++
    }

    fun skipStTerminated() {
        while (i < len) {
            val ch = raw[i]
            if (ch == '\u0007' || ch == '\u009C') {
                i++
                break
            }
            if (ch == '\u001B' && i + 1 < len && raw[i + 1] == '\\') {
                i += 2
                break
            }
            i++
        }
    }

    while (i < len) {
        val ch = raw[i]
        if (ch == '\u001B') {
            i++
            if (i >= len) break
            when (raw[i]) {
                '[' -> {
                    i++
                    skipCsi()
                }
                ']', 'P', 'X', '^', '_' -> {
                    i++
                    skipStTerminated()
                }
                else -> {
                    i += if (Character.isHighSurrogate(raw[i]) && i + 1 < len && Character.isLowSurrogate(raw[i + 1])) 2 else 1
                }
            }
            continue
        }
        if (ch == '\u009B') {
            i++
            skipCsi()
            continue
        }
        if (ch == '\u0090' || ch == '\u0098' || ch == '\u009D' || ch == '\u009E' || ch == '\u009F') {
            i++
            skipStTerminated()
            continue
        }
        if ((ch < ' ' && ch != '\n' && ch != '\t') || ch in '\u007F'..'\u009F') {
            i++
            continue
        }
        out.append(ch)
        i++
    }
    return out.toString()
}

/**
 * Pure-Kotlin block parser covering headings, fenced code (and Mermaid), GFM pipe tables,
 * bullet/ordered/task lists, blockquotes, collapsible details, thematic breaks, and paragraphs.
 */
object OpenCodeMarkdownParser {
    private const val MAX_DETAILS_DEPTH = 16
    private val WHITESPACE_REGEX = Regex("\\s+")

    private sealed interface DetailsSegment {
        data class Prose(val text: String) : DetailsSegment
        data class Details(
            val summary: String,
            val body: String,
            val defaultOpen: Boolean,
            val unclosed: Boolean,
        ) : DetailsSegment
    }

    private data class TagHit(
        val start: Int,
        val end: Int,
        val defaultOpen: Boolean = false,
    )

    fun parse(markdown: String): List<OpenCodeMarkdownBlock> =
        parseInternal(markdown = markdown, healTail = false, depth = 0)

    fun parseStreaming(markdown: String): List<OpenCodeMarkdownBlock> =
        parseInternal(markdown = markdown, healTail = true, depth = 0)

    private fun parseInternal(
        markdown: String,
        healTail: Boolean,
        depth: Int,
    ): List<OpenCodeMarkdownBlock> {
        if (markdown.isEmpty()) return emptyList()
        val normalized = stripAnsiAndControls(markdown).replace("\r\n", "\n").replace('\r', '\n')
        if (depth >= MAX_DETAILS_DEPTH) {
            val prose = if (healTail) MarkdownTailHeal.healLastBlock(normalized) else normalized
            return parseLines(prose.split('\n'))
        }
        val segments = splitDetailsSegments(normalized)
        val out = ArrayList<OpenCodeMarkdownBlock>()
        val lastIdx = segments.lastIndex
        segments.forEachIndexed { idx, segment ->
            val isLast = idx == lastIdx
            when (segment) {
                is DetailsSegment.Prose -> {
                    val text = if (healTail && isLast) MarkdownTailHeal.healLastBlock(segment.text) else segment.text
                    out.addAll(parseLines(text.split('\n')))
                }
                is DetailsSegment.Details -> {
                    val healInner = healTail && isLast && segment.unclosed && segment.body.isNotEmpty()
                    val innerBlocks = if (segment.body.isBlank()) {
                        emptyList()
                    } else {
                        parseInternal(markdown = segment.body, healTail = healInner, depth = depth + 1)
                    }
                    out += OpenCodeMarkdownBlock.DetailsBlock(
                        summary = InlineMarkdownParser.parse(segment.summary),
                        blocks = innerBlocks,
                        defaultOpen = segment.defaultOpen,
                    )
                }
            }
        }
        return out
    }

    private fun splitDetailsSegments(cleaned: String): List<DetailsSegment> {
        val segments = ArrayList<DetailsSegment>()
        val proseBuf = StringBuilder()
        var activeFence: Pair<Char, Int>? = null
        var detailsDepth = 0
        var detailsDefaultOpen = false
        val detailsInner = StringBuilder()

        var pos = 0
        while (pos < cleaned.length) {
            val nlIdx = cleaned.indexOf('\n', startIndex = pos)
            val lineEnd = if (nlIdx >= 0) nlIdx else cleaned.length
            val hasNl = nlIdx >= 0
            val lineNoNl = cleaned.substring(pos, lineEnd)
            val lineWithNl = if (hasNl) cleaned.substring(pos, nlIdx + 1) else lineNoNl
            val nextPos = if (hasNl) nlIdx + 1 else cleaned.length

            val fence = activeFence
            if (fence != null) {
                val trimmedFence = lineNoNl.trimStart(' ')
                if (lineNoNl.length - trimmedFence.length <= 3 && isClosingFence(trimmedFence, fence.first, fence.second)) {
                    activeFence = null
                }
                if (detailsDepth > 0) detailsInner.append(lineWithNl) else proseBuf.append(lineWithNl)
                pos = nextPos
                continue
            }

            val openedFence = parseFenceLine(lineNoNl)
            if (openedFence != null) {
                activeFence = openedFence
                if (detailsDepth > 0) detailsInner.append(lineWithNl) else proseBuf.append(lineWithNl)
                pos = nextPos
                continue
            }

            val scanLine = maskInlineCodeSpans(lineNoNl)
            var cursor = 0
            var wroteProseOnLine = false
            while (cursor < lineNoNl.length) {
                if (detailsDepth == 0) {
                    val openHit = matchDetailsOpen(scanLine, cursor)
                    if (openHit != null) {
                        if (proseBuf.isNotEmpty()) {
                            segments += DetailsSegment.Prose(proseBuf.toString())
                            proseBuf.setLength(0)
                        }
                        detailsDepth = 1
                        detailsDefaultOpen = openHit.defaultOpen
                        detailsInner.setLength(0)
                        cursor = openHit.end
                        wroteProseOnLine = false
                        continue
                    }
                    proseBuf.append(lineNoNl, cursor, lineNoNl.length)
                    wroteProseOnLine = true
                    cursor = lineNoNl.length
                } else {
                    val nextOpen = findNextDetailsOpen(scanLine, cursor)
                    val nextClose = findNextDetailsClose(scanLine, cursor)
                    when {
                        nextOpen != null && (nextClose == null || nextOpen.start < nextClose.start) -> {
                            detailsInner.append(lineNoNl, cursor, nextOpen.end)
                            detailsDepth++
                            cursor = nextOpen.end
                        }
                        nextClose != null -> {
                            detailsInner.append(lineNoNl, cursor, nextClose.start)
                            detailsDepth--
                            if (detailsDepth == 0) {
                                val (summary, body) = extractDetailsSummary(detailsInner.toString())
                                segments += DetailsSegment.Details(summary, body, detailsDefaultOpen, unclosed = false)
                                detailsInner.setLength(0)
                            } else {
                                detailsInner.append(lineNoNl, nextClose.start, nextClose.end)
                            }
                            cursor = nextClose.end
                        }
                        else -> {
                            detailsInner.append(lineNoNl, cursor, lineNoNl.length)
                            cursor = lineNoNl.length
                        }
                    }
                }
            }
            if (hasNl) {
                if (detailsDepth > 0) {
                    detailsInner.append('\n')
                } else if (wroteProseOnLine || lineNoNl.isEmpty()) {
                    proseBuf.append('\n')
                }
            }
            pos = nextPos
        }

        if (detailsDepth > 0) {
            val (summary, body) = extractDetailsSummary(detailsInner.toString())
            segments += DetailsSegment.Details(summary, body, detailsDefaultOpen, unclosed = true)
        }
        if (proseBuf.isNotEmpty()) {
            segments += DetailsSegment.Prose(proseBuf.toString())
        }
        return segments
    }

    private fun parseFenceLine(line: String): Pair<Char, Int>? {
        val trimmed = line.trimStart(' ')
        if (line.length - trimmed.length > 3) return null
        val match = matchFence(trimmed) ?: return null
        return match.first to match.second
    }

    private fun maskInlineCodeSpans(line: String): String {
        if (!line.contains('`')) return line
        val len = line.length
        val out = StringBuilder(len)
        var pos = 0
        var i = 0
        while (i < len) {
            if (line[i] != '`') {
                i++
                continue
            }
            val openStart = i
            while (i < len && line[i] == '`') i++
            val runLen = i - openStart
            var j = i
            var closeStart = -1
            while (j < len) {
                val next = line.indexOf('`', startIndex = j)
                if (next < 0) break
                var k = next
                while (k < len && line[k] == '`') k++
                if (k - next == runLen) {
                    closeStart = next
                    break
                }
                j = k
            }
            if (closeStart >= 0) {
                val spanEnd = closeStart + runLen
                out.append(line, pos, openStart)
                repeat(spanEnd - openStart) { out.append(' ') }
                pos = spanEnd
                i = spanEnd
            }
        }
        if (pos == 0) return line
        out.append(line, pos, len)
        return out.toString()
    }

    private fun matchDetailsOpen(line: String, start: Int): TagHit? {
        var idx = start
        while (idx < line.length && (line[idx] == ' ' || (start > 0 && line[idx] == '\t'))) idx++
        if (start == 0 && idx > 3) return null
        return parseDetailsOpenAt(line, idx)
    }

    private fun findNextDetailsOpen(line: String, start: Int): TagHit? {
        var idx = start
        while (idx < line.length) {
            val lt = line.indexOf('<', startIndex = idx)
            if (lt < 0) return null
            val hit = parseDetailsOpenAt(line, lt)
            if (hit != null) return hit
            idx = lt + 1
        }
        return null
    }

    private fun parseDetailsOpenAt(line: String, idx: Int): TagHit? {
        if (idx + 9 > line.length || line[idx] != '<') return null
        if (!line.regionMatches(idx + 1, "details", 0, 7, ignoreCase = true)) return null
        val firstAfter = line[idx + 8]
        if (!firstAfter.isWhitespace() && firstAfter != '>') return null
        val gtOff = line.indexOf('>', startIndex = idx + 8)
        if (gtOff < 0) return null
        val attrs = line.substring(idx + 8, gtOff)
        val defaultOpen = attrs.split(WHITESPACE_REGEX).any { tok ->
            tok.equals("open", ignoreCase = true) || tok.startsWith("open=", ignoreCase = true)
        }
        return TagHit(start = idx, end = gtOff + 1, defaultOpen = defaultOpen)
    }

    private fun findNextDetailsClose(line: String, start: Int): TagHit? {
        var idx = start
        while (idx < line.length) {
            val lt = line.indexOf("</", startIndex = idx)
            if (lt < 0) return null
            if (lt + 10 <= line.length && line.regionMatches(lt + 2, "details", 0, 7, ignoreCase = true)) {
                val gtOff = line.indexOf('>', startIndex = lt + 9)
                if (gtOff >= 0 && line.substring(lt + 9, gtOff).isBlank()) {
                    return TagHit(start = lt, end = gtOff + 1)
                }
            }
            idx = lt + 2
        }
        return null
    }

    private fun extractDetailsSummary(inner: String): Pair<String, String> {
        val trimmedStart = inner.trimStart()
        val offset = inner.length - trimmedStart.length
        if (trimmedStart.length >= 8 && trimmedStart.regionMatches(0, "<summary", 0, 8, ignoreCase = true)) {
            if (trimmedStart.length == 8) return "Details" to ""
            val afterName = trimmedStart[8]
            if (afterName == '>' || afterName.isWhitespace()) {
                val openGt = inner.indexOf('>', startIndex = offset + 8)
                if (openGt < 0) return "Details" to ""
                val contentStart = openGt + 1
                val closePos = inner.indexOf("</summary", startIndex = contentStart, ignoreCase = true)
                if (closePos >= 0) {
                    val closeGt = inner.indexOf('>', startIndex = closePos + 9)
                    if (closeGt >= 0) {
                        val summaryRaw = inner.substring(contentStart, closePos)
                        val body = inner.substring(closeGt + 1).removePrefix("\n").trimEnd()
                        return cleanSummaryText(summaryRaw) to body
                    }
                }
                return cleanSummaryText(inner.substring(contentStart)) to ""
            }
        }
        return "Details" to inner.trim()
    }

    private fun cleanSummaryText(raw: String): String {
        val out = StringBuilder(raw.length)
        var inTag = false
        for (ch in raw) {
            when {
                ch == '<' -> inTag = true
                ch == '>' -> inTag = false
                !inTag && (ch == '\n' || ch == '\r') -> out.append(' ')
                !inTag -> out.append(ch)
            }
        }
        return out.toString().trim().split(WHITESPACE_REGEX).filter { it.isNotEmpty() }.joinToString(" ")
            .ifEmpty { "Details" }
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
                    val closeTrim = lines[i].trimStart(' ')
                    if (lines[i].length - closeTrim.length <= 3 && isClosingFence(closeTrim, fenceChar, fenceLen)) {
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
