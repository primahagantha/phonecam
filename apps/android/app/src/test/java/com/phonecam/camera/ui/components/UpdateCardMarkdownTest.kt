package com.phonecam.camera.ui.components

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class UpdateCardMarkdownTest {

    @Test
    fun `parseChangelogBlocks parses heading levels 1 through 4 and clamps deeper levels`() {
        val md = """
            # Release **v1.6.0**
            ## What's New
            ### Camera2 `60fps`
            #### Internal Notes
            ##### Deep Heading
            #NoSpaceHeading
        """.trimIndent()

        val blocks = parseChangelogBlocks(md)
        assertEquals(
            listOf(
                ChangelogBlock.Heading(1, "Release **v1.6.0**"),
                ChangelogBlock.Heading(2, "What's New"),
                ChangelogBlock.Heading(3, "Camera2 `60fps`"),
                ChangelogBlock.Heading(4, "Internal Notes"),
                ChangelogBlock.Heading(4, "Deep Heading"),
                ChangelogBlock.Heading(1, "NoSpaceHeading"),
            ),
            blocks,
        )
    }

    @Test
    fun `parseChangelogBlocks preserves nested bullet indentation and bullet markers`() {
        val md = """
            - Top dash
              * Nested star (depth 1)
                • Deep bullet (depth 2)
            • Top unicode bullet
        """.trimIndent()

        val blocks = parseChangelogBlocks(md)
        assertEquals(
            listOf(
                ChangelogBlock.Bullet(0, "Top dash"),
                ChangelogBlock.Bullet(1, "Nested star (depth 1)"),
                ChangelogBlock.Bullet(2, "Deep bullet (depth 2)"),
                ChangelogBlock.Bullet(0, "Top unicode bullet"),
            ),
            blocks,
        )
    }

    @Test
    fun `parseChangelogBlocks parses numbered lists and horizontal rules`() {
        val md = """
            1. First step
            2. Second step
              3. Nested numbered step
            ---
            ***
            ___
            Regular paragraph
        """.trimIndent()

        val blocks = parseChangelogBlocks(md)
        assertEquals(
            listOf(
                ChangelogBlock.Numbered(0, 1, "First step"),
                ChangelogBlock.Numbered(0, 2, "Second step"),
                ChangelogBlock.Numbered(1, 3, "Nested numbered step"),
                ChangelogBlock.Divider,
                ChangelogBlock.Divider,
                ChangelogBlock.Divider,
                ChangelogBlock.Paragraph("Regular paragraph"),
            ),
            blocks,
        )
    }

    @Test
    fun `parseInlineMarkdown parses bold, inline code, markdown links, and bare https urls`() {
        val spans = parseInlineMarkdown(
            "Use **60 FPS** via `CameraController` ([Release Notes](https://github.com/primahagantha/phonecam/releases/tag/v1.6.0)) or https://github.com/primahagantha/phonecam.",
        )

        assertEquals(
            listOf(
                ChangelogInlineSpan.Text("Use "),
                ChangelogInlineSpan.Bold("60 FPS"),
                ChangelogInlineSpan.Text(" via "),
                ChangelogInlineSpan.Code("CameraController"),
                ChangelogInlineSpan.Text(" ("),
                ChangelogInlineSpan.Link(
                    label = "Release Notes",
                    url = "https://github.com/primahagantha/phonecam/releases/tag/v1.6.0",
                ),
                ChangelogInlineSpan.Text(") or "),
                ChangelogInlineSpan.Link(
                    label = "https://github.com/primahagantha/phonecam",
                    url = "https://github.com/primahagantha/phonecam",
                ),
                ChangelogInlineSpan.Text("."),
            ),
            spans,
        )
    }

    @Test
    fun `parseInlineMarkdown blocks non-https links from becoming clickable`() {
        val spans = parseInlineMarkdown(
            "See [Insecure](http://example.com) and [Script](javascript:alert(1)) and http://plain.example.com",
        )

        assertFalse(spans.any { it is ChangelogInlineSpan.Link })
        assertEquals(
            listOf(
                ChangelogInlineSpan.Text("See Insecure and Script and http://plain.example.com"),
            ),
            spans,
        )
    }

    @Test
    fun `isSafeMarkdownHttpsUrl only allows well-formed https urls`() {
        assertTrue(isSafeMarkdownHttpsUrl("https://github.com/primahagantha/phonecam"))
        assertTrue(isSafeMarkdownHttpsUrl("https://example.com/path?a=1#frag"))
        assertFalse(isSafeMarkdownHttpsUrl("http://github.com/primahagantha/phonecam"))
        assertFalse(isSafeMarkdownHttpsUrl("javascript:alert(1)"))
        assertFalse(isSafeMarkdownHttpsUrl("file:///etc/passwd"))
        assertFalse(isSafeMarkdownHttpsUrl("https://user:pass@github.com/foo"))
        assertFalse(isSafeMarkdownHttpsUrl("https://"))
    }
}
