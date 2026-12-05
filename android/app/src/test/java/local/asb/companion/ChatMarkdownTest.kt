package local.asb.companion

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import local.asb.companion.data.Palette
import local.asb.companion.data.contrast
import local.asb.companion.ui.MdBlock
import local.asb.companion.ui.MdEntry
import local.asb.companion.ui.MdKind
import local.asb.companion.ui.activityColorsOf
import local.asb.companion.ui.CHAT_TITLE
import local.asb.companion.ui.CODE_FOLD_PREVIEW
import local.asb.companion.ui.CODE_FOLD_THRESHOLD
import local.asb.companion.ui.chatBarSubtitle
import local.asb.companion.ui.chatBarTitle
import local.asb.companion.ui.chatTurnLabel
import local.asb.companion.ui.chatTurnLabelIsYours
import local.asb.companion.ui.codeFoldButtonText
import local.asb.companion.ui.codeLineCount
import local.asb.companion.ui.foldedCodeText
import local.asb.companion.ui.headingSizeSp
import local.asb.companion.ui.hex
import local.asb.companion.ui.isThematicBreak
import local.asb.companion.ui.listEntry
import local.asb.companion.ui.mdAnnotated
import local.asb.companion.ui.mdBlocks
import local.asb.companion.ui.mdInline
import local.asb.companion.ui.phoneTurnText
import local.asb.companion.ui.scrollThumbColor
import local.asb.companion.ui.scrollThumbRange
import local.asb.companion.ui.shouldFoldCode
import local.asb.companion.ui.tableRuleColor
import local.asb.companion.data.ChatTurn
import local.asb.companion.data.Thread
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

// The chat Markdown subset: every block and inline rule of the brief, and the linear-time promise.
class ChatMarkdownTest {
    private val colors = activityColorsOf(Palette(
        background = "#000000", text = "#ffffff", accent = "#ffb900", muted = "#bcbcbc", divider = "#030303",
    ))

    private fun plain(text: String) = mdInline(text).text

    /** The text of each inline span of [text] with the given [kind], as written. */
    private fun runs(text: String, kind: MdKind): List<String> {
        val inline = mdInline(text)
        return inline.spans.filter { kind in it.kinds }.map { inline.text.substring(it.start, it.end) }
    }

    // Blocks.

    @Test fun atxHeadingsOfOneToSixHashesAndTheirSizes() {
        val blocks = mdBlocks("# One\n## Two\n### Three\n#### Four\n##### Five\n###### Six")
        assertEquals(listOf(1, 2, 3, 4, 5, 6), blocks.map { (it as MdBlock.Heading).level })
        assertEquals(listOf(17, 15, 14, 13, 13, 13), (1..6).map(::headingSizeSp))
        assertEquals("One", (blocks[0] as MdBlock.Heading).text)
        // Seven hashes, or a hash with no space, is a paragraph.
        assertTrue(mdBlocks("####### Seven").single() is MdBlock.Paragraph)
        assertTrue(mdBlocks("#NoSpace").single() is MdBlock.Paragraph)
        // A closing run of hashes is no content.
        assertEquals("Title", (mdBlocks("## Title ##").single() as MdBlock.Heading).text)
    }

    @Test fun paragraphsKeepSoftLineBreaksAndBlankLinesSplit() {
        assertEquals(listOf(MdBlock.Paragraph("one\ntwo"), MdBlock.Paragraph("three")), mdBlocks("one\ntwo\n\nthree"))
    }

    @Test fun fencedCodeTakesTheInfoStringAndKeepsTheLines() {
        val block = mdBlocks("```kotlin\nval a = 1\nval b = 2\n```").single() as MdBlock.Code
        assertEquals("kotlin", block.info)
        assertEquals("val a = 1\nval b = 2", block.code)
        val tilde = mdBlocks("~~~\nx\n~~~").single() as MdBlock.Code
        assertEquals("", tilde.info)
        assertEquals("x", tilde.code)
        // Text after a closed fence is a paragraph again.
        val after = mdBlocks("```\ncode\n```\ntext")
        assertEquals(MdBlock.Code("", "code"), after[0])
        assertEquals(MdBlock.Paragraph("text"), after[1])
    }

    @Test fun anUnclosedFenceRunsToTheEndOfTheTurnAsCode() {
        val block = mdBlocks("```\nline 1\nline 2").single() as MdBlock.Code
        assertEquals("line 1\nline 2", block.code)
    }

    @Test fun indentedCodeAndPlainTextStayText() {
        assertEquals(listOf(MdBlock.Paragraph("    four spaces is plain text")), mdBlocks("    four spaces is plain text"))
    }

    @Test fun bulletAndOrderedListsAndTheirNesting() {
        val items = mdBlocks("- a\n* b\n+ c\n1. d\n2) e").single() as MdBlock.Items
        assertEquals(listOf("-", "*", "+", "1.", "2)"), items.entries.map { it.marker })
        assertEquals(listOf("a", "b", "c", "d", "e"), items.entries.map { it.text })
        // 2 spaces is one level deeper; 4 levels at most.
        val nested = mdBlocks("- a\n  - b\n    - c\n        - deep").single() as MdBlock.Items
        assertEquals(listOf(0, 1, 2, 3), nested.entries.map { it.depth })
        // No space after the marker is no list line.
        assertEquals(null, listEntry("-no"))
        assertEquals(null, listEntry("1.no"))
    }

    @Test fun taskItemsShowAsBoxes() {
        val items = mdBlocks("- [ ] todo\n- [x] done\n- [X] Done too").single() as MdBlock.Items
        assertEquals(listOf(false, true, true), items.entries.map { it.task })
        assertEquals(listOf("todo", "done", "Done too"), items.entries.map { it.text })
    }

    @Test fun blockQuotesNest() {
        val quote = mdBlocks("> outer\n> > inner\n> back").single() as MdBlock.Quote
        // The nested quote is its own block inside the outer one.
        assertEquals("outer", (quote.blocks[0] as MdBlock.Paragraph).text)
        val nested = quote.blocks[1] as MdBlock.Quote
        assertEquals(MdBlock.Paragraph("inner"), nested.blocks.single())
        assertEquals("back", (quote.blocks[2] as MdBlock.Paragraph).text)
    }

    @Test fun thematicBreaksAreRules() {
        assertEquals(listOf(MdBlock.Rule), mdBlocks("---"))
        assertEquals(listOf(MdBlock.Rule), mdBlocks("***"))
        assertEquals(listOf(MdBlock.Rule), mdBlocks("___"))
        assertTrue(isThematicBreak("- - -"))
        assertFalse(isThematicBreak("--"))
    }

    @Test fun tablesParseHeadersAlignmentsEscapedPipesAndPaddedRows() {
        val table = mdBlocks(
            "| Name | Role | Score | Notes |\n" +
                "|:---|:---:|---:|---|\n" +
                "| Ada | Core \\| Lead | 99 | **bold** |\n" +
                "| Grace | Compiler |\n" +
                "| Lin | Ops | 80 | ok | extra |",
        ).single() as MdBlock.Table
        assertEquals(listOf("Name", "Role", "Score", "Notes"), table.headers)
        assertEquals(listOf(TextAlign.Start, TextAlign.Center, TextAlign.End, TextAlign.Start), table.alignments)
        assertEquals(
            listOf(
                listOf("Ada", "Core | Lead", "99", "**bold**"),
                listOf("Grace", "Compiler", "", ""),
                listOf("Lin", "Ops", "80", "ok"),
            ),
            table.rows,
        )
    }

    @Test fun tablesAllowOptionalOuterPipesAndKeepUnseparatedPipesAsParagraphs() {
        val bare = mdBlocks("Key | Value\n--- | ---:\nmode | fast").single() as MdBlock.Table
        assertEquals(listOf("Key", "Value"), bare.headers)
        assertEquals(listOf(TextAlign.Start, TextAlign.End), bare.alignments)
        assertEquals(listOf(listOf("mode", "fast")), bare.rows)

        val headerOnly = mdBlocks("| Only | Header |\n|---|---:|").single() as MdBlock.Table
        assertEquals(listOf("Only", "Header"), headerOnly.headers)
        assertTrue(headerOnly.rows.isEmpty())

        // Without a matching separator row, pipe lines stay a plain paragraph.
        val noSeparator = mdBlocks("| a | b |\n| 1 | 2 |").single() as MdBlock.Paragraph
        assertEquals("| a | b |\n| 1 | 2 |", noSeparator.text)

        val wrongWidth = mdBlocks("| a | b |\n|---|---|---|").single() as MdBlock.Paragraph
        assertEquals("| a | b |\n|---|---|---|", wrongWidth.text)

        // An escaped pipe alone does not start a table.
        val escapedOnly = mdBlocks("a \\| b\n---")
        assertTrue(escapedOnly[0] is MdBlock.Paragraph)
    }

    @Test fun tableInsideQuoteParsesAsTableAndInsideListItemStaysAsWritten() {
        val quoted = mdBlocks("> | A | B |\n> |---|---|\n> | 1 | 2 |").single() as MdBlock.Quote
        assertEquals(
            listOf(
                MdBlock.Table(
                    headers = listOf("A", "B"),
                    alignments = listOf(TextAlign.Start, TextAlign.Start),
                    rows = listOf(listOf("1", "2")),
                ),
            ),
            quoted.blocks,
        )

        val listed = mdBlocks("- | A | B |\n  |---|---|\n  | 1 | 2 |")
        assertEquals(
            listOf(
                MdBlock.Items(listOf(MdEntry(0, "-", null, "| A | B |"))),
                MdBlock.Paragraph("  |---|---|\n  | 1 | 2 |"),
            ),
            listed,
        )
    }

    // Inline.

    @Test fun boldItalicAndStrike() {
        assertEquals("bold", runs("**bold**", MdKind.Bold).single())
        assertEquals("bold", runs("__bold__", MdKind.Bold).single())
        assertEquals("it", runs("*it*", MdKind.Italic).single())
        assertEquals("it", runs("_it_", MdKind.Italic).single())
        assertEquals("gone", runs("~~gone~~", MdKind.Strike).single())
        assertEquals("both", runs("***both***", MdKind.Bold).single())
        assertTrue(MdKind.Italic in mdInline("***both***").spans.single().kinds)
    }

    @Test fun anUnderscoreInsideAWordIsNoItalic() {
        assertTrue(runs("a_b_c", MdKind.Italic).isEmpty())
        assertEquals("a_b_c", plain("a_b_c"))
        // A lone star pair doubles as italic around a word boundary.
        assertEquals("word", runs("a *word* b", MdKind.Italic).single())
    }

    @Test fun codeSpansAreMonospaceAndKeepTheirText() {
        assertEquals("x = 1", runs("`x = 1`", MdKind.Code).single())
        // A space on both ends of a code span is padding.
        assertEquals("x", runs("` x `", MdKind.Code).single())
    }

    @Test fun linksAndAutolinksShowPlainTextAndAreNotTappable() {
        assertEquals("ASB", runs("see [ASB](https://example.com)", MdKind.Link).single())
        assertEquals("https://example.com", runs("<https://example.com>", MdKind.Link).single())
        val annotated: AnnotatedString = mdAnnotated(mdInline("[ASB](https://example.com) <https://x.test>"), colors)
        assertFalse(annotated.hasLinkAnnotations(0, annotated.length))
        assertTrue(annotated.getLinkAnnotations(0, annotated.length).isEmpty())
        assertTrue(annotated.spanStyles.isEmpty())
        // The URL is never shown, only the text.
        assertFalse(annotated.text.contains("(https://example.com)"))
    }

    @Test fun imagesShowTheirAltTextInBracketsAndNeverLoad() {
        assertEquals("[the alt]", plain("![the alt](https://example.com/a.png)"))
        assertTrue(mdInline("![the alt](https://example.com/a.png)").spans.isEmpty())
    }

    @Test fun backslashEscapesAndHtmlAsText() {
        assertEquals("*not italic*", plain("\\*not italic\\*"))
        assertEquals("<b>x</b>", plain("<b>x</b>"))
        // An escaped bracket is no link.
        assertTrue(mdInline("\\[x](y)").spans.none { MdKind.Link in it.kinds })
    }

    @Test fun aBrokenMarkerStaysText() {
        assertEquals("**no close", plain("**no close"))
        assertEquals("~ single", plain("~ single"))
        assertEquals("`open", plain("`open"))
    }

    @Test fun theStylingMatchesTheKinds() {
        val styles = mdAnnotated(mdInline("**b** *i* ~~s~~ [**b** *i* `c`](u)"), colors).spanStyles.map { it.item }
        assertTrue(styles.any { it.fontWeight == FontWeight.Bold })
        assertTrue(styles.any { it.fontStyle == FontStyle.Italic })
        assertTrue(styles.any { it.textDecoration == TextDecoration.LineThrough })
        assertTrue(styles.any { it.fontFamily == FontFamily.Monospace && it.background == colors.track })
        assertTrue(styles.none { it.color == colors.accent || it.textDecoration == TextDecoration.Underline })
        assertTrue(mdAnnotated(mdInline("[Plain](https://example.com)"), colors).spanStyles.isEmpty())
    }

    // Safety.

    @Test fun theParserNeverThrows() {
        for (input in listOf("", "\n", "\u0000", "#", "```", "> ", "- ", "[", "![", "<", "**", "___x", "\"\"\"")) {
            mdBlocks(input)
            mdInline(input)
        }
    }

    @Test fun deepQuotesAndBracketsStayPlainText() {
        // 12 levels of quote nesting render; deeper text is not dropped, only flattened.
        val deep = ">".repeat(12) + " x"
        val outer = mdBlocks(deep).single() as MdBlock.Quote
        assertTrue(outer.blocks.all { it is MdBlock.Quote || it is MdBlock.Paragraph })
        assertEquals("[[x", mdInline("[[x").text)
    }

    @Test fun aLongLineOfMarkersParsesUnder200Ms() {
        for (marker in listOf("*", "_", "`", ">", "<", "[", "**", "__", "~~")) {
            val line = marker.repeat(20_000)
            val start = System.nanoTime()
            mdBlocks(line)
            mdInline(line)
            val ms = (System.nanoTime() - start) / 1_000_000
            assertTrue("$marker took $ms ms", ms < 200)
        }
    }

    // Labels.

    @Test fun theTurnLabelsFollowTheRole() {
        assertEquals("You", chatTurnLabel(ChatTurn("user", "", "x", 1, false)))
        assertEquals("You, from the phone", chatTurnLabel(ChatTurn("peer", "Pixel", "x", 1, false, fromPhone = true)))
        assertEquals("Peer · docs", chatTurnLabel(ChatTurn("peer", "docs", "x", 1, false)))
        assertEquals("Peer", chatTurnLabel(ChatTurn("peer", "", "x", 1, false)))
        assertEquals("Claude", chatTurnLabel(ChatTurn("assistant", "", "x", 1, false), "claude-desktop-code"))
        assertEquals("Codex", chatTurnLabel(ChatTurn("assistant", "", "x", 1, false), "codex"))
        assertEquals("OpenCode", chatTurnLabel(ChatTurn("assistant", "", "x", 1, false), "opencode"))
        assertEquals("Antigravity", chatTurnLabel(ChatTurn("assistant", "", "x", 1, false), "antigravity"))
        assertEquals("Assistant", chatTurnLabel(ChatTurn("assistant", "", "x", 1, false)))
        assertTrue(chatTurnLabelIsYours(ChatTurn("user", "", "x", 1, false)))
        assertTrue(chatTurnLabelIsYours(ChatTurn("peer", "Pixel", "x", 1, false, fromPhone = true)))
        assertFalse(chatTurnLabelIsYours(ChatTurn("peer", "docs", "x", 1, false)))
        assertFalse(chatTurnLabelIsYours(ChatTurn("assistant", "", "x", 1, false)))
        assertNotEquals("Peer · docs", chatTurnLabel(ChatTurn("peer", "docs", "x", 1, false, fromPhone = true)))
    }

    @Test fun aPhoneTurnStillDropsItsFirstLine() {
        assertEquals("Look at the build", phoneTurnText("[Sent from the owner's phone.]\nLook at the build"))
        assertEquals(MdEntry(0, "-", null, "x"), listEntry("- x"))
        assertEquals(MdBlock.Paragraph("plain"), mdBlocks("plain").single())
        assertEquals(Color(0xFF000000), colors.background)
    }

    // Layout: the chat source itself holds the full-width rule (no Compose UI test runtime is in the project).

    @Test fun theTurnsFillTheWidthWithNoBubbleAndACopyableBody() {
        val source = java.io.File("src/main/java/local/asb/companion/ui/ChatScreen.kt").readText()
        assertFalse(source.contains("fillMaxWidth(.82f)"))
        assertFalse(source.contains("RoundedCornerShape"))
        assertTrue(source.contains("Column(Modifier.fillMaxWidth().semantics(mergeDescendants = true) {})"))
        assertTrue(source.contains("SelectionContainer"))
        // The weight sits on the Column's direct child, so the list leaves room for the composer.
        assertTrue(source.contains("Box(Modifier.weight(1f).fillMaxWidth())"))
        assertTrue(source.contains("SelectionContainer(Modifier.fillMaxSize())"))
        assertTrue(source.contains("HorizontalDivider"))
        assertTrue(source.contains("ChatMarkdown("))
        // The state lines and the composer stay as they were.
        assertTrue(source.contains("CHAT_OLDER"))
        assertTrue(source.contains("MessageComposer("))
        assertTrue(source.contains("messageReasonLine("))
    }

    // The title of the chat top bar; the layout itself is in ChatScreenTest.

    @Test fun theTopBarShowsTheRowTitleOrChat() {
        assertEquals("Fix the build", chatBarTitle(Thread(title = "  Fix\n the    build ")))
        assertEquals("Chat", chatBarTitle(Thread(title = "")))
        assertEquals("Chat", chatBarTitle(Thread(title = " \n\t")))
        assertEquals("Chat", chatBarTitle(null))
    }

    @Test fun aMemberRowNamesItsMachineAfterTheTitle() {
        val member = Thread(title = "Fix", remote = true, machineName = "workLP")
        assertEquals("Fix", chatBarTitle(member))
        assertEquals("workLP", chatBarSubtitle(member))
        assertEquals("another machine", chatBarSubtitle(member.copy(machineName = "")))
        assertEquals("", chatBarSubtitle(Thread(title = "Fix")))
        assertEquals("", chatBarSubtitle(null))
        assertEquals("Chat", CHAT_TITLE)
    }

    @Test fun tableRulesAreNeverStrongerThanTheTurnDivider() {
        // Item L3: the header rule uses the divider color at most; the row rules are fainter.
        for (palette in listOf(Palette(), Palette(background = "#ffffff", text = "#111111", divider = "#dddddd"))) {
            val divider = activityColorsOf(palette).divider
            assertEquals(divider, tableRuleColor(0, divider))
            assertEquals(divider.copy(alpha = .45f), tableRuleColor(1, divider))
            assertEquals(divider.copy(alpha = .45f), tableRuleColor(5, divider))
        }
        val source = java.io.File("src/main/java/local/asb/companion/ui/ChatMarkdown.kt").readText()
        val table = source.substringAfter("private fun MdTableView(").substringBefore("internal fun scrollThumbRange(")
        assertTrue(table.contains("color = tableRuleColor(it, colors.divider)"))
        assertFalse(table.contains("colors.edge"))
    }

    @Test fun quoteRailUsesTheContrastEdge() {
        val source = java.io.File("src/main/java/local/asb/companion/ui/ChatMarkdown.kt").readText()
        val quote = source.substringAfter("is MdBlock.Quote -> Row").substringBefore("MdBlock.Rule ->")
        assertTrue(quote.contains("fillMaxHeight().background(colors.edge)"))
    }

    @Test fun horizontalScrollThumbTracksOverflowAndMeetsContrastFloor() {
        assertNull(scrollThumbRange(0, 0, 300))
        assertNull(scrollThumbRange(0, -1, 300))
        assertNull(scrollThumbRange(0, Int.MAX_VALUE, 300))

        val start = scrollThumbRange(0, 300, 300)!!
        assertEquals(0f, start.first, 0.001f)
        assertEquals(0.5f, start.second, 0.001f)

        val end = scrollThumbRange(300, 300, 300)!!
        assertEquals(0.5f, end.first, 0.001f)
        assertEquals(1f, end.second, 0.001f)

        val clamped = scrollThumbRange(0, 10_000, 100)!!
        assertEquals(0.15f, clamped.second - clamped.first, 0.001f)

        for (palette in listOf(
            Palette(),
            Palette(background = "#000000", text = "#ffffff", accent = "#ffb900", muted = "#bcbcbc", divider = "#030303"),
            Palette(background = "#ffffff", text = "#111111", accent = "#0055cc", muted = "#555555", divider = "#dddddd"),
        )) {
            val theme = activityColorsOf(palette)
            val tableThumb = scrollThumbColor(theme.background, theme.text)
            val codeThumb = scrollThumbColor(theme.track, theme.text)
            assertTrue(contrast(tableThumb.hex(), theme.background.hex()) >= 3.0)
            assertTrue(contrast(codeThumb.hex(), theme.track.hex()) >= 3.0)
        }
    }

    @Test fun codeBlocksUseEighteenSpLineHeightAndScrollIndicatorReplacesScrollFade() {
        val source = java.io.File("src/main/java/local/asb/companion/ui/ChatMarkdown.kt").readText()
        assertFalse(source.contains("scrollFade"))
        assertTrue(source.contains("lineHeight = 18.sp"))
        assertTrue(source.contains("HorizontalScrollIndicator("))
    }

    @Test fun tallCodeBlocksFoldAboveTwentyFourLinesAndKeepPreviewAndButtonLabels() {
        assertEquals(24, CODE_FOLD_THRESHOLD)
        assertEquals(10, CODE_FOLD_PREVIEW)
        assertEquals(0, codeLineCount(""))
        assertEquals(1, codeLineCount("one"))
        val twentyFour = (1..24).joinToString("\n") { "line $it" }
        val twentyFive = (1..25).joinToString("\n") { "line $it" }
        assertEquals(24, codeLineCount(twentyFour))
        assertEquals(25, codeLineCount(twentyFive))
        assertFalse(shouldFoldCode(""))
        assertFalse(shouldFoldCode(twentyFour))
        assertTrue(shouldFoldCode(twentyFive))
        assertEquals(twentyFour, foldedCodeText(twentyFour, expanded = false))
        assertEquals((1..10).joinToString("\n") { "line $it" }, foldedCodeText(twentyFive, expanded = false))
        assertEquals(twentyFive, foldedCodeText(twentyFive, expanded = true))
        assertEquals("Show all 60 lines", codeFoldButtonText(60, expanded = false))
        assertEquals("Show fewer lines", codeFoldButtonText(60, expanded = true))
    }

    @Test fun proseSizesTablePaddingAndTallCodeButtonFollowTheLayoutRules() {
        val source = java.io.File("src/main/java/local/asb/companion/ui/ChatMarkdown.kt").readText()
        assertTrue(source.contains("is MdBlock.Paragraph -> Text(mdAnnotated(mdInline(block.text), colors), fontSize = 14.sp, lineHeight = 22.sp,"))
        val entrySection = source.substringAfter("private fun MdEntryView(")
        assertTrue(entrySection.contains("Text(marker, fontSize = 14.sp, lineHeight = 22.sp,"))
        assertTrue(entrySection.contains("Text(mdAnnotated(mdInline(entry.text), colors), fontSize = 14.sp, lineHeight = 22.sp,"))
        assertTrue(source.contains("Modifier.padding(horizontal = 6.dp, vertical = 4.dp)"))
        val foldButton = source.substringAfter("if (foldable) {").substringBefore("is MdBlock.Items")
        assertTrue(foldButton.contains("colors = ButtonDefaults.textButtonColors(contentColor = colors.choice)"))
        assertTrue(foldButton.contains(".heightIn(min = 48.dp)"))
        assertTrue(foldButton.contains("codeFoldButtonText(lineCount, expanded)"))
    }
}
