// Portions Copyright (c) 2026 Anomaly (anomalyco/opencode-mobile), MIT License.
package io.github.segfawlt.gravityzilla.ui.markdown

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class OpenCodeMarkdownTest {
    @Test
    fun tailHealRepairsUnclosedStreamingMarkersAndLeavesCompletedTextAlone() {
        assertEquals("Hello **world**", MarkdownTailHeal.healLastBlock("Hello **world"))
        assertEquals("Run `cargo test`", MarkdownTailHeal.healLastBlock("Run `cargo test"))
        assertEquals("See docs", MarkdownTailHeal.healLastBlock("See [docs](https://exam"))
        assertEquals("Trailing", MarkdownTailHeal.healLastBlock("Trailing **"))
        assertEquals("Completed **bold** text.\n\n", MarkdownTailHeal.healLastBlock("Completed **bold** text.\n\n"))
    }

    @Test
    fun blockParserHandlesHeadingsTaskListsBlockquotesTablesCodeAndMermaid() {
        val md = """
            # Title

            > Quoted note

            - [x] Done task
            - [ ] Open task

            | Name | Status |
            | :--- | ---: |
            | wire | ok |

            ```kotlin
            val answer = 42
            ```

            ```mermaid
            graph LR
            A[Phone] --> B[Hub]
            ```
        """.trimIndent()

        val blocks = OpenCodeMarkdownBlock.parse(md)
        assertTrue(blocks.any { it is OpenCodeMarkdownBlock.Heading && it.level == 1 && it.content.plainText == "Title" })
        assertTrue(blocks.any { it is OpenCodeMarkdownBlock.BlockQuote })
        val list = blocks.filterIsInstance<OpenCodeMarkdownBlock.BulletList>().single()
        assertEquals(listOf(true, false), list.items.map { it.checked })
        val table = blocks.filterIsInstance<OpenCodeMarkdownBlock.Table>().single()
        assertEquals(listOf("Name", "Status"), table.headers.map { it.plainText })
        assertEquals(listOf(TableAlignment.Left, TableAlignment.Right), table.alignments)
        assertEquals("ok", table.rows.single()[1].plainText)
        assertTrue(blocks.any { it is OpenCodeMarkdownBlock.CodeBlock && it.language == "kotlin" })
        assertTrue(blocks.any { it is OpenCodeMarkdownBlock.MermaidBlock && it.source.contains("A[Phone] --> B[Hub]") })
    }

    @Test
    fun syntaxHighlighterTokenizesKotlinRustAndCapsLongMultibyteUtf8LinesSafely() {
        val kotlinTokens = SyntaxHighlighter.tokens("fun greet(): String = \"hi\" // ok\nval n = 42", "kotlin")
        assertTrue(kotlinTokens.any { it.kind == SyntaxHighlighter.TokenKind.Keyword })
        assertTrue(kotlinTokens.any { it.kind == SyntaxHighlighter.TokenKind.Type })
        assertTrue(kotlinTokens.any { it.kind == SyntaxHighlighter.TokenKind.String })
        assertTrue(kotlinTokens.any { it.kind == SyntaxHighlighter.TokenKind.Comment })
        assertTrue(kotlinTokens.any { it.kind == SyntaxHighlighter.TokenKind.Number })

        val rustTokens = SyntaxHighlighter.tokens("pub fn run(x: i32) -> i32 { return x; }", "rust")
        assertTrue(rustTokens.any { it.kind == SyntaxHighlighter.TokenKind.Keyword })

        // > 1,000 UTF-8 byte line with multi-byte emoji surrogate pairs (4 bytes each).
        val longUtf8Line = "val s = \"" + "🚀".repeat(300) + "\" // trailing\nval next = 1"
        assertTrue(longUtf8Line.substringBefore('\n').toByteArray(Charsets.UTF_8).size > 1_000)
        val cappedTokens = SyntaxHighlighter.tokens(longUtf8Line, "kotlin")
        for (tok in cappedTokens) {
            assertTrue("start in range", tok.start in 0..longUtf8Line.length)
            assertTrue("end in range", tok.end in tok.start..longUtf8Line.length)
            if (tok.start > 0 && tok.start < longUtf8Line.length) {
                assertFalse(
                    "token start must not split surrogate pair",
                    Character.isLowSurrogate(longUtf8Line[tok.start]),
                )
            }
            if (tok.end > 0 && tok.end < longUtf8Line.length) {
                assertFalse(
                    "token end must not split surrogate pair",
                    Character.isLowSurrogate(longUtf8Line[tok.end]),
                )
            }
        }
        // Must still tokenize the normal line after the capped long line.
        assertTrue(cappedTokens.any { it.kind == SyntaxHighlighter.TokenKind.Number && longUtf8Line.substring(it.start, it.end) == "1" })
    }

    @Test
    fun diffPreviewLinesClassifiesHunkAddedRemovedContextAndStripsHeaders() {
        val patch = """
            --- a/Foo.kt
            +++ b/Foo.kt
            @@ -1,3 +1,3 @@
             unchanged
            -oldLine()
            +newLine()
        """.trimIndent()

        val lines = DiffPreviewLines.parse(patch)
        assertEquals(
            listOf(
                DiffPreviewLines.Kind.Hunk,
                DiffPreviewLines.Kind.Context,
                DiffPreviewLines.Kind.Removed,
                DiffPreviewLines.Kind.Added,
            ),
            lines.map { it.kind },
        )
        assertFalse(lines.any { it.text.startsWith("---") || it.text.startsWith("+++") })
    }

    @Test
    fun fencedCodeTailHealClosesUnclosedCodeFence() {
        val raw = "Here is code:\n```kotlin\nval x = 42"
        val healed = MarkdownTailHeal.healLastBlock(raw)
        assertTrue("Expected healed fenced code to end with closing fence", healed.trimEnd().endsWith("```"))
        val blocks = OpenCodeMarkdownBlock.parse(healed)
        assertTrue(blocks.any { it is OpenCodeMarkdownBlock.CodeBlock && it.language == "kotlin" && it.code.contains("val x = 42") })
    }

    @Test
    fun inlineLinksAttachClickableUrlAnnotationAndMermaidParsesLabelsAndBackEdges() {
        val colors = io.github.segfawlt.gravityzilla.ui.OpenCodeColors.resolve(
            io.github.segfawlt.gravityzilla.ui.AppTheme.OpenCode,
            isDark = true,
        )
        val para = OpenCodeMarkdownBlock.parse(
            "Read [docs](https://example.com/docs), [http](http://example.org/a), [mail](mailto:hi@example.com) or [bad](javascript:alert(1))",
        )
            .filterIsInstance<OpenCodeMarkdownBlock.Paragraph>()
            .single()
        val annotated = para.content.toAnnotatedString(colors)
        val links = annotated.getLinkAnnotations(0, annotated.length)
        assertEquals(3, links.size)
        val urls = links.map { (it.item as androidx.compose.ui.text.LinkAnnotation.Url).url }
        assertEquals(
            listOf("https://example.com/docs", "http://example.org/a", "mailto:hi@example.com"),
            urls,
        )

        val mermaidSource = """
            graph LR
            A[Client] -->|send| B[Server]
            B -->|retry| A
            A --> A
        """.trimIndent()
        val (nodes, edges) = parseSimpleMermaid(mermaidSource)
        assertEquals(listOf("A", "B"), nodes.map { it.id })
        assertEquals(3, edges.size)
        assertEquals("send", edges[0].label)
        assertEquals("B", edges[1].from)
        assertEquals("A", edges[1].to)
        assertEquals("retry", edges[1].label)
        assertEquals("A", edges[2].from)
        assertEquals("A", edges[2].to)
    }
}
