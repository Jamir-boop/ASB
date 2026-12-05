package local.asb.companion

import local.asb.companion.data.Palette
import local.asb.companion.data.Thread
import local.asb.companion.data.contrast
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import local.asb.companion.ui.Composer
import local.asb.companion.ui.chatEdit
import local.asb.companion.ui.ComposerStatus
import local.asb.companion.ui.MENTION_GIVE_UP
import local.asb.companion.ui.MENTION_MAX
import local.asb.companion.ui.MENTION_TOO_LONG
import local.asb.companion.ui.Mention
import local.asb.companion.ui.MentionItem
import local.asb.companion.ui.DRAFT_LIMIT
import local.asb.companion.ui.MESSAGE_LIMIT
import local.asb.companion.ui.activityColorsOf
import local.asb.companion.ui.hex
import local.asb.companion.ui.hexColor
import local.asb.companion.ui.mentionAfterEdit
import local.asb.companion.ui.mentionCandidates
import local.asb.companion.ui.mentionHeader
import local.asb.companion.ui.mentionInsert
import local.asb.companion.ui.mentionMaxVisibleRows
import local.asb.companion.ui.mentionQuery
import local.asb.companion.ui.mentionScrollThumb
import local.asb.companion.ui.mentionSubtitle
import local.asb.companion.ui.mentionTitle
import local.asb.companion.ui.mentionTitleMatch
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import local.asb.companion.ui.mentionToken
import local.asb.companion.ui.scrollThumbColor
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

// The @ mention of the composer (MN): the token, the title cut, the candidates, the order and the cap, the insert, and the rules.
class MentionsTest {
    private val fixedId = "0123456789abcdef0123456789abcdef"

    private fun row(id: String, title: String, reference: String, updatedAtMs: Long = 0, provider: String = "claude-desktop-code",
        providerLabel: String = "Claude Desktop Code", remote: Boolean = false, machine: String = "",
        compactReference: String = "") =
        Thread(id = id, title = title, reference = reference, compactReference = compactReference, updatedAtMs = updatedAtMs,
            provider = provider, providerLabel = providerLabel, remote = remote, machineName = machine)

    @Test fun theTitleLosesControlCharactersAndIsCutAtSixtyCodePoints() {
        assertEquals("AB CD", mentionTitle("A\nB\t CD"))
        assertEquals("ABCD", mentionTitle("A\u0000B\u0007C\u001fD"))
        assertEquals("x".repeat(60), mentionTitle("x".repeat(100)))
        // The cut counts code points, so 60 astral characters stay whole (120 UTF-16 units).
        val astral = "😀".repeat(70)
        val cut = mentionTitle(astral)
        assertEquals(60, cut.codePointCount(0, cut.length))
        assertEquals(120, cut.length)
    }

    @Test fun mentionTitleHighlightsTheOriginalAccentedCharacters() {
        val title = "🟦 Cafe\u0301 budget"
        val highlighted = mentionTitleMatch(title, "FÉ")
        assertEquals(title, highlighted.text)
        val match = highlighted.spanStyles.single()
        assertEquals(FontWeight.SemiBold, match.item.fontWeight)
        assertEquals("fe\u0301", title.substring(match.start, match.end))
        assertTrue(mentionTitleMatch(title, "").spanStyles.isEmpty())
        assertTrue(mentionTitleMatch(title, "workLP").spanStyles.isEmpty())
    }

    @Test fun theReferenceIsCopiedExactlyFromTheRow() {
        val reference = "asb:1/claude-desktop-code/local_abc-123?machine=m1&session=x"
        val item = mentionCandidates(listOf(row("cl/1", "Fix", reference)), "").single()
        assertEquals(reference, item.reference)
        assertEquals("@Fix ($reference)", mentionToken(item))
        assertEquals("Hi @Fix ($reference) ", mentionInsert("Hi @Fi", Mention(start = 3, end = 6, query = "Fi"), item))
    }

    @Test fun mentionTokenPrefersCompactReferenceAndFallsBackToFull() {
        val full = "asb:1/0123456789abcdef/codex/0123456789abcdef0123456789abcdef/codex:11111111-1111-4111-8111-111111111111"
        val compact = "asb:0123/abcdefgh"
        val withCompact = mentionCandidates(listOf(row("cl/1", "Fix", full, compactReference = compact)), "").single()
        assertEquals("@Fix ($compact)", mentionToken(withCompact))
        assertEquals("Hi @Fix ($compact) ", mentionInsert("Hi @Fi", Mention(start = 3, end = 6, query = "Fi"), withCompact))
        // An unsafe compact reference (space or control char) falls back to the full reference.
        val unsafe = mentionCandidates(listOf(row("cl/1", "Fix", full, compactReference = "asb:0123/abcd ef")), "").single()
        assertEquals("@Fix ($full)", mentionToken(unsafe))
        // An older PC with no compactReference keeps the full reference.
        val older = mentionCandidates(listOf(row("cl/1", "Fix", full)), "").single()
        assertEquals("@Fix ($full)", mentionToken(older))
    }

    @Test fun anAtOpensOnlyAtTheStartOrAfterASpaceOrNewline() {
        assertEquals(0 to "", mentionQuery("@", 1))
        assertEquals(0 to "abc", mentionQuery("@abc", 4))
        assertEquals(3 to "abc", mentionQuery("hi @abc", 7))
        assertEquals(3 to "", mentionQuery("hi @", 4))
        assertEquals(3 to "x", mentionQuery("hi\n@x", 5))
        // Email-like `a@b` never opens the list; neither does an @ after a tab or a comma.
        assertNull(mentionQuery("a@b", 3))
        assertNull(mentionQuery("a@", 2))
        assertNull(mentionQuery("hi\t@x", 5))
        assertNull(mentionQuery("hi,@x", 5))
        // The cursor before the @ is outside the token.
        assertNull(mentionQuery("hi @x", 2))
    }

    @Test fun theQueryRunsToTheCursorAndMayHoldSpaces() {
        assertEquals(3 to "my session name", mentionQuery("hi @my session name", 19))
        // Only up to the cursor: text after it is not the query.
        assertEquals(3 to "my", mentionQuery("hi @my session name", 6))
    }

    @Test fun aSpaceRightAfterAPickedOrTypedAtClosesTheListOrKeepsItOpen() {
        val rows = listOf(row("cl/1", "Alpha", "asb:1/a"))
        // A typed @ lists every row with a reference.
        val listed = mentionAfterEdit(Mention(), "@", 1, rows)
        assertTrue(listed.shown)
        assertEquals(1, listed.items.size)
        // A space right after @ with no pick closes the list.
        assertFalse(mentionAfterEdit(listed, "@ ", 2, rows).open)
        // A newline in the query closes it too.
        assertFalse(mentionAfterEdit(Mention(), "@al\npha", 7, rows).open)
        // A picked token stays plain text, also when the cursor comes back into it.
        val picked = Mention(pickedToken = "@Alpha (asb:1/a)")
        val text = "@Alpha (asb:1/a) more words"
        assertFalse(mentionAfterEdit(picked, text, text.length, rows).open)
        assertFalse(mentionAfterEdit(picked, text, 5, rows).open)
        // A new @ after the picked token opens a new list.
        val second = text + " @Al"
        assertTrue(mentionAfterEdit(picked, second, second.length, rows).shown)
        // Deleting the picked token clears the mark, so a retyped @ opens the list again.
        assertTrue(mentionAfterEdit(picked, "@Al", 3, rows).shown)
    }

    @Test fun anEmptyMatchClosesAfterThreeMoreCharacters() {
        val rows = listOf(row("cl/1", "Alpha", "asb:1/a"))
        // "Al" matches; then a query that matches nothing stays open with no item for 2 more characters.
        var state = mentionAfterEdit(Mention(), "@Al", 3, rows)
        assertTrue(state.shown)
        val twoMore = mentionAfterEdit(state, "@Alzz", 5, rows)
        assertTrue(twoMore.open)
        assertFalse(twoMore.shown)
        assertEquals(2, twoMore.matchedAt)
        // 3 more characters close it.
        assertFalse(mentionAfterEdit(state, "@Alzzz", 6, rows).open)
        assertEquals(3, MENTION_GIVE_UP)
    }

    @Test fun aRowWithoutAReferenceIsNeverListedAndAMemberMatchesItsMachine() {
        val rows = listOf(
            row("cl/1", "Alpha", ""),
            row("cl/2", "Beta", "asb:1/b", remote = true, machine = "workLP"),
            row("cl/3", "Gamma", "asb:1/c"),
        )
        assertEquals(listOf("Beta", "Gamma"), mentionCandidates(rows, "").map { it.title })
        // A member row matches its machine name; a local row has no machine to match.
        assertEquals(listOf("Beta"), mentionCandidates(rows, "worklp").map { it.title })
        assertTrue(mentionCandidates(rows, "ASB:1/C").isEmpty())
    }

    @Test fun theMatchIgnoresCaseAndAccents() {
        val rows = listOf(row("cl/1", "Café résumé", "asb:1/a"), row("cl/2", "Résumé", "asb:1/b"))
        assertEquals(listOf("Café résumé"), mentionCandidates(rows, "CAFE").map { it.title })
        // An exact prefix sorts first, then the title that only contains the query.
        assertEquals(listOf("Résumé", "Café résumé"), mentionCandidates(rows, "resume").map { it.title })
        // A query with accents matches the same titles.
        assertEquals(listOf("Résumé", "Café résumé"), mentionCandidates(rows, "résumé").map { it.title })
    }

    @Test fun anExactPrefixComesFirstThenTheNewestAndAtMostEightShow() {
        val rows = listOf(
            row("cl/1", "a fix the build", "asb:1/1", updatedAtMs = 500),
            row("cl/2", "Fix the tests", "asb:1/2", updatedAtMs = 100),
            row("cl/3", "Fix the docs", "asb:1/3", updatedAtMs = 300),
            row("cl/4", "prefix fix", "asb:1/4", updatedAtMs = 900),
        )
        // "fix" is a prefix of cl/2 and cl/3 only: those come first, newest first, then the titles that contain it.
        assertEquals(listOf("Fix the docs", "Fix the tests", "prefix fix", "a fix the build"),
            mentionCandidates(rows, "fix").map { it.title })
        // The cap is 8, and the newest of the rest fills it.
        val many = (1..12).map { row("cl/$it", "Task $it", "asb:1/$it", updatedAtMs = it * 10L) }
        val listed = mentionCandidates(many, "task")
        assertEquals(MENTION_MAX, listed.size)
        assertEquals(8, MENTION_MAX)
        assertEquals(listOf("Task 12", "Task 11", "Task 10", "Task 9", "Task 8", "Task 7", "Task 6", "Task 5"),
            listed.map { it.title })
        // A prefix sorts above a newer title that only contains the query.
        val mixed = listOf(row("cl/1", "build fix", "asb:1/x", updatedAtMs = 9_000), row("cl/2", "Fix", "asb:1/y", updatedAtMs = 1))
        assertEquals(listOf("Fix", "build fix"), mentionCandidates(mixed, "fix").map { it.title })
    }

    @Test fun theInsertReplacesTheAtTokenAndAddsOneTrailingSpace() {
        val item = mentionCandidates(listOf(row("cl/1", "Fix the\nbuild", "asb:1/a")), "").single()
        // The shown title is one line with its spaces made one; the text is the message, with no hidden expansion.
        assertEquals("Fix the build", item.title)
        assertEquals("Fix the build", mentionTitle(item.title))
        assertEquals("Look at @Fix the build (asb:1/a) ", mentionInsert("Look at @Fix", Mention(start = 8, end = 12), item))
        // The draft after the field's text: only the token is replaced, and one space follows.
        val fix = MentionItem("Fix", "Claude Desktop Code", "", "asb:1/a", 0, false)
        val mention = mentionAfterEdit(Mention(), "say @fi", 7, listOf(row("cl/1", "Fix", "asb:1/a")))
        assertEquals("say @Fix (asb:1/a) ", mentionInsert("say @fi", mention, fix))
    }

    @Test fun anInsertCanGoAboveTheSendLimitButNotTheDraftLimit() {
        val item = MentionItem("Fix", "Claude Desktop Code", "", "asb:1/a", 0, false)
        val token = mentionToken(item) + " "
        val room = DRAFT_LIMIT - token.codePointCount(0, token.length)
        val text = "x".repeat(room) + "@f"
        val mention = Mention(start = room, end = room + 2, query = "f")
        val next = mentionInsert(text, mention, item)
        assertEquals(DRAFT_LIMIT, next!!.codePointCount(0, next.length))
        assertFalse(Composer().type(next).canSend())
        // One more character of draft passes the limit: no insert, and the caller shows the contract note.
        val tooLong = mentionInsert("x" + text, mention.copy(start = room + 1, end = room + 3), item)
        assertNull(tooLong)
        assertEquals("The message is too long.", MENTION_TOO_LONG)
        // A closed list inserts nothing.
        assertNull(mentionInsert(text, Mention(), item))
    }

    @Test fun aPickIsADraftEditSoANewDraftAfterAFailureGetsANewMessageId() {
        val item = MentionItem("Fix", "Claude Desktop Code", "", "asb:1/a", 0, false)
        val inserted = mentionInsert("Hi @F", Mention(start = 3, end = 5), item)!!
        // While Ready the ID stays, as for any typed edit.
        assertEquals(fixedId, Composer(draft = "Hi @F", messageId = fixedId).type(inserted).messageId)
        // After a refusal the pick is a new draft, so its ID is new, as today.
        val refused = Composer(draft = "Hi @F", messageId = fixedId, status = ComposerStatus.Refused,
            serverText = "Cannot send now.")
        assertNotEquals(fixedId, refused.type(inserted).messageId)
    }

    @Test fun theListItemsAreButtonsWithTheTitleAndTheCountIsSpoken() {
        // No Compose UI test runtime: the source holds the button role, the title description, and the spoken count.
        val source = java.io.File("src/main/java/local/asb/companion/ui/Mentions.kt").readText()
        assertTrue(source.contains("clickable(role = Role.Button)"))
        assertTrue(source.contains("contentDescription = item.title"))
        assertTrue(source.contains("mentionHeader("))
        assertTrue(source.contains("3.dp"))
        assertTrue(source.contains("Dismiss suggestions"))
        assertTrue(source.contains("48.dp"))
        val composer = java.io.File("src/main/java/local/asb/companion/ui/Composer.kt").readText()
        val mentionAt = composer.indexOf("MentionList(")
        val fieldAt = composer.indexOf("OutlinedTextField(")
        assertTrue(mentionAt in 0 until fieldAt)
        val screen = java.io.File("src/main/java/local/asb/companion/ui/ChatScreen.kt").readText()
        // Back closes the list before it leaves the chat.
        assertTrue(screen.contains("BackHandler(enabled = mention.shown)"))
        assertTrue(screen.contains("mentionAfterEdit("))
    }

    @Test fun anEditOfTheFieldIsTheDraftThatSendReads() {
        // 2026-11-28: the field showed the text but the composer kept an empty draft, so Send stayed off.
        val edit = chatEdit(Composer(), Mention(), TextFieldValue("Hello", TextRange(5)), emptyList())
        assertEquals("Hello", edit.composer.draft)
        assertTrue(edit.composer.canSend())
        assertEquals("Hello", edit.field.text)
        val over = "x".repeat(MESSAGE_LIMIT + 5)
        val kept = chatEdit(Composer(), Mention(), TextFieldValue(over, TextRange(over.length)), emptyList())
        assertEquals(over, kept.composer.draft)
        assertEquals(over, kept.field.text)
        assertFalse(kept.composer.canSend())
        val long = "x".repeat(DRAFT_LIMIT + 5)
        val cut = chatEdit(Composer(), Mention(), TextFieldValue(long, TextRange(long.length)), emptyList())
        assertEquals(DRAFT_LIMIT, cut.composer.draft.length)
        assertEquals(cut.composer.draft, cut.field.text)
        assertEquals(DRAFT_LIMIT, cut.field.selection.end)
    }

    @Test fun mentionHeaderFormatsSingularAndPluralMatches() {
        assertEquals("Tap a session to insert · 1 match", mentionHeader(1, 1))
        assertEquals("Tap a session to insert · 8 matches", mentionHeader(8, 8))
        // Item L6: a list cut to MENTION_MAX says so and asks for a longer query.
        assertEquals("Tap a session to insert · 8 of 12 matches, type more to narrow", mentionHeader(8, 12))
    }

    @Test fun theMentionKeepsTheCountOfAllMatchesBeforeTheCut() {
        val many = (1..12).map { row("cl/$it", "Bill task $it", "asb:1/$it", updatedAtMs = it * 10L) }
        val cut = mentionAfterEdit(Mention(), "@bill", 5, many)
        assertEquals(MENTION_MAX, cut.items.size)
        assertEquals(12, cut.total)
        assertEquals("Tap a session to insert · 8 of 12 matches, type more to narrow", mentionHeader(cut.items.size, cut.total))
        val few = mentionAfterEdit(Mention(), "@bill task 1", 12, many)
        assertEquals(4, few.items.size)
        assertEquals(4, few.total)
        assertEquals("Tap a session to insert · 4 matches", mentionHeader(few.items.size, few.total))
    }

    @Test fun mentionScrollThumbHandlesNoOverflowAndScrollPositions() {
        assertNull(mentionScrollThumb(0, 0, 240))
        assertNull(mentionScrollThumb(0, Int.MAX_VALUE, 240))
        assertNull(mentionScrollThumb(0, -10, 240))

        val top = mentionScrollThumb(0, 240, 240)!!
        assertEquals(0f, top.first, 1e-5f)
        assertEquals(0.5f, top.second, 1e-5f)

        val mid = mentionScrollThumb(120, 240, 240)!!
        assertEquals(0.25f, mid.first, 1e-5f)
        assertEquals(0.75f, mid.second, 1e-5f)

        val bottom = mentionScrollThumb(240, 240, 240)!!
        assertEquals(0.5f, bottom.first, 1e-5f)
        assertEquals(1f, bottom.second, 1e-5f)

        val tiny = mentionScrollThumb(500, 10_000, 10)!!
        assertTrue(tiny.first in 0f..1f)
        assertTrue(tiny.second in 0f..1f)
        assertEquals(0.15f, tiny.second - tiny.first, 1e-5f)
    }

    @Test fun mentionMaxVisibleRowsRespondsToImeVisibility() {
        // Item L6: with the keyboard open a window of 800 dp or more shows 4 rows, a shorter one 3; closed always 5.
        assertEquals(3, mentionMaxVisibleRows(true, 799.dp))
        assertEquals(4, mentionMaxVisibleRows(true, 800.dp))
        assertEquals(4, mentionMaxVisibleRows(true, 850.dp))
        assertEquals(5, mentionMaxVisibleRows(false, 600.dp))
        assertEquals(5, mentionMaxVisibleRows(false, 850.dp))
    }

    @Test fun mentionSubtitleAddsTheRowAgeAsTheCardsShowIt() {
        val now = 10 * 3_600_000L
        val local = MentionItem("Billing docs", "Claude Desktop Code", "", "ref", now - 2 * 3_600_000L, false)
        assertEquals("Claude Desktop Code · 2h ago", mentionSubtitle(local, now))
        assertEquals("Claude Desktop Code · workLP · 5m ago",
            mentionSubtitle(local.copy(machine = "workLP", updatedAtMs = now - 5 * 60_000L), now))
        assertEquals("Codex · Just now", mentionSubtitle(local.copy(provider = "Codex", updatedAtMs = now), now))
    }

    @Test fun mentionScrollThumbContrastMeetsThreeToOneOnSurfaceContainerAcrossPalettes() {
        val palettes = listOf(
            Palette(),
            Palette(background = "#000000", text = "#ffffff", accent = "#ffb900"),
            Palette(mode = "custom", background = "#101418", text = "#e8e4dc", accent = "#f0b45a", muted = "#8e8b85"),
            Palette(background = "#fafafa", text = "#1c1c1e", accent = "#1a5fb4", muted = "#6e6e73"),
        )
        for (palette in palettes) {
            val colors = activityColorsOf(palette)
            val surface = hexColor(palette.highlight)
            val thumb = scrollThumbColor(surface, colors.text)
            val ratio = contrast(thumb.hex(), surface.hex())
            assertTrue("Expected >= 3.0 contrast for $palette, got $ratio", ratio >= 3.0)
        }
    }

    @Test fun mentionListSourceUsesRaisedSurfaceCenteredRowsAndLineHeights() {
        val source = java.io.File("src/main/java/local/asb/companion/ui/Mentions.kt").readText()
        assertTrue(source.contains("surfaceContainer"))
        assertTrue(source.contains("scrollThumbColor(surface, colors.text)"))
        assertTrue(source.contains("lineHeight = 18.sp"))
        // Item L1 (round 8): the header and the subtitles are 12 sp, as all other secondary chat text.
        assertFalse(source.contains("11.sp"))
        assertFalse(source.contains("lineHeight = 16.sp"))
        assertTrue(source.contains("Arrangement.Center"))
        assertTrue(source.contains("mentionMaxVisibleRows(imeVisible, windowHeight)"))
    }
}
