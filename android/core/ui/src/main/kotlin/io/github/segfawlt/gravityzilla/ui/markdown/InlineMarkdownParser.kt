// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui.markdown

/**
 * Pure-Kotlin inline markdown parser handling code spans, links, bold, italic,
 * strikethrough, backslash escapes, and WHATWG HTML character references via [HtmlEntities].
 */
object InlineMarkdownParser {
    fun parse(raw: String): InlineText {
        if (raw.isEmpty()) return InlineText.Empty
        val runs = ArrayList<InlineRun>()
        parseInto(raw, 0, raw.length, bold = false, italic = false, strike = false, link = null, out = runs)
        return InlineText(mergeAdjacent(runs))
    }

    private fun parseInto(
        s: String,
        start: Int,
        end: Int,
        bold: Boolean,
        italic: Boolean,
        strike: Boolean,
        link: String?,
        out: MutableList<InlineRun>,
    ) {
        val plain = StringBuilder()
        fun flush() {
            if (plain.isNotEmpty()) {
                out += InlineRun(plain.toString(), bold, italic, strike, code = false, link = link)
                plain.setLength(0)
            }
        }

        var i = start
        while (i < end) {
            val c = s[i]
            // Backslash escape.
            if (c == '\\' && i + 1 < end && s[i + 1] in ESCAPABLE) {
                plain.append(s[i + 1])
                i += 2
                continue
            }
            // HTML entity reference.
            if (c == '&') {
                val decoded = decodeEntity(s, i, end)
                if (decoded != null) {
                    plain.append(decoded.first)
                    i = decoded.second
                    continue
                }
            }
            // Code span.
            if (c == '`') {
                var runLen = 1
                while (i + runLen < end && s[i + runLen] == '`') runLen++
                val close = findClosingBackticks(s, i + runLen, end, runLen)
                if (close >= 0) {
                    flush()
                    var code = s.substring(i + runLen, close).replace('\n', ' ')
                    if (code.length >= 2 && code.first() == ' ' && code.last() == ' ' && code.any { it != ' ' }) {
                        code = code.substring(1, code.length - 1)
                    }
                    out += InlineRun(code, bold, italic, strike, code = true, link = link)
                    i = close + runLen
                    continue
                } else {
                    plain.append(s, i, i + runLen)
                    i += runLen
                    continue
                }
            }
            // Inline link: [label](url).
            if (c == '[' && link == null) {
                val closeBracket = findMatchingBracket(s, i, end)
                if (closeBracket >= 0 && closeBracket + 1 < end && s[closeBracket + 1] == '(') {
                    val closeParen = findClosingParen(s, closeBracket + 2, end)
                    if (closeParen >= 0) {
                        val url = s.substring(closeBracket + 2, closeParen).trim()
                        flush()
                        parseInto(s, i + 1, closeBracket, bold, italic, strike, url.takeIf { it.isNotEmpty() }, out)
                        i = closeParen + 1
                        continue
                    }
                }
            }
            // Strikethrough ~~...~~.
            if (c == '~' && i + 1 < end && s[i + 1] == '~') {
                val close = s.indexOf("~~", i + 2)
                if (close in (i + 3) until end) {
                    flush()
                    parseInto(s, i + 2, close, bold, italic, strike = true, link = link, out = out)
                    i = close + 2
                    continue
                }
            }
            // Bold + italic *** / ___, bold ** / __, italic * / _.
            if (c == '*' || c == '_') {
                var runLen = 1
                while (i + runLen < end && s[i + runLen] == c) runLen++
                val isWordBoundaryOk = c == '*' || i == start || !s[i - 1].isLetterOrDigit()
                if (isWordBoundaryOk && runLen >= 2) {
                    val marker = if (runLen >= 3) c.toString().repeat(3) else c.toString().repeat(2)
                    val close = findClosingMarker(s, i + runLen, end, marker)
                    if (close > i + runLen) {
                        flush()
                        val useBold = true
                        val useItalic = italic || runLen >= 3
                        parseInto(s, i + marker.length, close, useBold, useItalic, strike, link, out)
                        i = close + marker.length
                        continue
                    }
                }
                if (isWordBoundaryOk && runLen == 1) {
                    val close = findClosingSingleMarker(s, i + 1, end, c)
                    if (close > i + 1) {
                        flush()
                        parseInto(s, i + 1, close, bold, italic = true, strike, link, out)
                        i = close + 1
                        continue
                    }
                }
                plain.append(s, i, i + runLen)
                i += runLen
                continue
            }
            plain.append(c)
            i++
        }
        flush()
    }

    private fun findClosingBackticks(s: String, from: Int, end: Int, len: Int): Int {
        var i = from
        while (i < end) {
            if (s[i] == '`') {
                var r = 1
                while (i + r < end && s[i + r] == '`') r++
                if (r == len) return i
                i += r
            } else {
                i++
            }
        }
        return -1
    }

    private fun findMatchingBracket(s: String, open: Int, end: Int): Int {
        var depth = 0
        var i = open
        while (i < end) {
            when (s[i]) {
                '\\' -> i += 2
                '[' -> { depth++; i++ }
                ']' -> {
                    depth--
                    if (depth == 0) return i
                    i++
                }
                else -> i++
            }
        }
        return -1
    }

    private fun findClosingParen(s: String, from: Int, end: Int): Int {
        var depth = 0
        var i = from
        while (i < end) {
            when (s[i]) {
                '\\' -> i += 2
                '(' -> { depth++; i++ }
                ')' -> if (depth == 0) return i else { depth--; i++ }
                else -> i++
            }
        }
        return -1
    }

    private fun findClosingMarker(s: String, from: Int, end: Int, marker: String): Int {
        val ch = marker[0]
        var i = from
        while (i <= end - marker.length) {
            if (s[i] == '\\') { i += 2; continue }
            if (s[i] == '`') {
                val close = findClosingBackticks(s, i + 1, end, 1)
                i = if (close >= 0) close + 1 else i + 1
                continue
            }
            if (s.startsWith(marker, i) && (ch == '*' || i + marker.length == end || !s[i + marker.length].isLetterOrDigit())) {
                return i
            }
            i++
        }
        return -1
    }

    private fun findClosingSingleMarker(s: String, from: Int, end: Int, ch: Char): Int {
        var i = from
        while (i < end) {
            if (s[i] == '\\') { i += 2; continue }
            if (s[i] == '`') {
                val close = findClosingBackticks(s, i + 1, end, 1)
                i = if (close >= 0) close + 1 else i + 1
                continue
            }
            if (s[i] == ch) {
                if (i + 1 < end && s[i + 1] == ch) {
                    i += 2
                    continue
                }
                if (s[i - 1] != ' ' && (ch == '*' || i + 1 == end || !s[i + 1].isLetterOrDigit())) {
                    return i
                }
            }
            i++
        }
        return -1
    }

    private fun decodeEntity(s: String, start: Int, end: Int): Pair<String, Int>? {
        val semi = s.indexOf(';', start + 1)
        if (semi < 0 || semi >= end || semi - start > 34) return null
        val ref = s.substring(start + 1, semi)
        if (ref.isEmpty()) return null
        if (ref.startsWith("#x", ignoreCase = true)) {
            val cp = ref.substring(2).toIntOrNull(16) ?: return null
            if (!Character.isValidCodePoint(cp)) return null
            return String(Character.toChars(cp)) to (semi + 1)
        }
        if (ref.startsWith("#")) {
            val cp = ref.substring(1).toIntOrNull(10) ?: return null
            if (!Character.isValidCodePoint(cp)) return null
            return String(Character.toChars(cp)) to (semi + 1)
        }
        val named = HtmlEntities.named[ref] ?: return null
        return named to (semi + 1)
    }

    private fun mergeAdjacent(runs: List<InlineRun>): List<InlineRun> {
        if (runs.size <= 1) return runs
        val merged = ArrayList<InlineRun>(runs.size)
        for (run in runs) {
            if (run.text.isEmpty()) continue
            val prev = merged.lastOrNull()
            if (prev != null &&
                prev.bold == run.bold &&
                prev.italic == run.italic &&
                prev.strikethrough == run.strikethrough &&
                prev.code == run.code &&
                prev.link == run.link
            ) {
                merged[merged.lastIndex] = prev.copy(text = prev.text + run.text)
            } else {
                merged += run
            }
        }
        return merged
    }

    private val ESCAPABLE = setOf(
        '\\', '`', '*', '_', '{', '}', '[', ']', '(', ')', '#', '+', '-', '.', '!', '|', '~',
    )
}
