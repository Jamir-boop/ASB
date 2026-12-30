package local.asb.companion

import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntRect
import androidx.compose.ui.unit.IntSize
import local.asb.companion.R
import local.asb.companion.data.Palette
import local.asb.companion.data.Thread
import local.asb.companion.ui.CARD_MARKS
import local.asb.companion.ui.CardTones
import local.asb.companion.ui.CompactMarkStyle
import local.asb.companion.ui.Filter
import local.asb.companion.ui.alertIsLimit
import local.asb.companion.ui.backgroundCounts
import local.asb.companion.ui.backgroundGaps
import local.asb.companion.ui.backgroundSentence
import local.asb.companion.ui.CornerControl
import local.asb.companion.ui.cardFontScale
import local.asb.companion.ui.cardTitle
import local.asb.companion.ui.cardTones
import local.asb.companion.ui.compactMarkStyle
import local.asb.companion.ui.compactStateText
import local.asb.companion.ui.cornerControls
import local.asb.companion.ui.cornerDescription
import local.asb.companion.ui.cornerReserve
import local.asb.companion.ui.cornerSlotEnd
import local.asb.companion.ui.cornerSlots
import local.asb.companion.ui.filteredRows
import local.asb.companion.ui.hexColor
import local.asb.companion.ui.inspectorPlace
import local.asb.companion.ui.inspectorReason
import local.asb.companion.ui.isViewOnly
import local.asb.companion.ui.COMFORTABLE_CARD_GAP
import local.asb.companion.ui.THREAD_STEPS
import local.asb.companion.ui.WORKING_PULSE_STEPS
import local.asb.companion.ui.WORKING_STEPS
import local.asb.companion.ui.COMFORTABLE_MIN_CARD_GAP
import local.asb.companion.ui.comfortableCardHeight
import local.asb.companion.ui.compactRowHeight
import local.asb.companion.ui.openLabel
import local.asb.companion.ui.openReason
import local.asb.companion.ui.movedRows
import local.asb.companion.ui.packColumns
import local.asb.companion.ui.panelReason
import local.asb.companion.ui.providerMarkTint
import local.asb.companion.ui.quietRow
import local.asb.companion.ui.rowMenuActions
import local.asb.companion.ui.rowPanelControls
import local.asb.companion.ui.rowWhere
import local.asb.companion.ui.threadLight
import local.asb.companion.ui.titleLines
import local.asb.companion.ui.viewOnlyTone
import local.asb.companion.ui.workingClockMs
import local.asb.companion.ui.workingDuration
import local.asb.companion.ui.workingSignAlpha
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class CardRulesTest {
    private val now = 1_800_000_000_000L
    private val gnome = Palette()
    private val custom = Palette("custom", "#101418", "#e8e4dc", "#f0b45a", "#a8a29a", "#3a3f46", "#f0b45a", "#f0b45a")
    private val idle = Thread(id = "a", state = "idle", updatedAtMs = now - 60_000)
    private val limited = idle.copy(limitResetsAtMs = now + 60_000)
    // Synthetic row with both background counts.
    private val background = idle.copy(id = "bg", title = "Build the docs", backgroundCommands = 1, backgroundAgents = 2)

    @Test fun backgroundCountsShowCommandsThenAgentsAndNothingAtZero() {
        assertEquals(listOf(R.drawable.ic_bg_command to 1, R.drawable.ic_bg_agent to 2), backgroundCounts(background))
        assertEquals(listOf(R.drawable.ic_bg_agent to 2), backgroundCounts(background.copy(backgroundCommands = 0)))
        assertEquals(emptyList<Pair<Int, Int>>(), backgroundCounts(idle))
    }

    @Test fun backgroundOptionOffShowsNoGlyphsAndNoSentence() {
        assertEquals(emptyList<Pair<Int, Int>>(), backgroundCounts(background, shown = false))
        assertEquals("", backgroundSentence(background, shown = false))
    }

    @Test fun backgroundSentenceIsExact() {
        assertEquals("1 command, 2 agents in the background", backgroundSentence(background))
        assertEquals("3 commands in the background", backgroundSentence(idle.copy(backgroundCommands = 3)))
        assertEquals("1 agent in the background", backgroundSentence(idle.copy(backgroundAgents = 1)))
        assertEquals("", backgroundSentence(idle))
        // The card joins its parts with ". ", so the sentence reads with its period.
        assertEquals("Idle. 1 command, 2 agents in the background. 1m",
            listOf("Idle", backgroundSentence(background), "1m").filter { it.isNotBlank() }.joinToString(". "))
    }

    @Test fun stateToneFollowsUpdateSessionRow() {
        fun state(row: Thread, palette: Palette = gnome) = cardTones(palette, row, false, false, false, now).state
        assertEquals(gnome.success, state(idle.copy(state = "working")))
        assertEquals(gnome.muted, state(idle.copy(state = "waiting")))
        assertEquals(gnome.text, state(idle.copy(state = "waiting", pending = true)))
        assertEquals(custom.muted, state(idle.copy(state = "waiting"), custom))
        assertEquals(gnome.muted, state(idle))
        assertEquals(gnome.muted, state(idle.copy(state = "unknown")))
        // Pending drops dim-label in both GNOME and Custom.
        assertEquals(gnome.text, state(idle.copy(pending = true, unread = true)))
        assertEquals(custom.text, state(idle.copy(pending = true, unread = true), custom))
        assertEquals(custom.accent, state(idle.copy(state = "working"), custom))
    }

    @Test fun quietRuleIsComfortableIdleReadOnly() {
        assertTrue(quietRow(idle, comfortable = true, drawerView = false, nowMs = now))
        assertTrue(quietRow(idle.copy(state = "waiting"), comfortable = true, drawerView = false, nowMs = now))
        assertTrue(quietRow(idle.copy(pinned = true), comfortable = true, drawerView = false, nowMs = now))
        assertFalse(quietRow(idle, comfortable = false, drawerView = false, nowMs = now))
        for (row in listOf(idle.copy(unread = true), idle.copy(questionAttention = true), idle.copy(pending = true),
            idle.copy(state = "working"), limited)) {
            assertFalse(row.toString(), quietRow(row, comfortable = true, drawerView = false, nowMs = now))
        }
        // A drawer row is quiet as a read row, but not while the Drawer pill shows it as unread.
        assertTrue(quietRow(idle.copy(drawer = true), comfortable = true, drawerView = false, nowMs = now))
        assertFalse(quietRow(idle.copy(drawer = true), comfortable = true, drawerView = true, nowMs = now))

        assertEquals(CardTones(gnome.quietTitle, gnome.quietCaption, gnome.quietCaption),
            cardTones(gnome, idle, true, false, false, now))
        assertEquals(CardTones(custom.quietTitle, custom.quietCaption, custom.quietCaption),
            cardTones(custom, idle, true, false, false, now))
        // Pressed returns to the normal roles.
        assertEquals(CardTones(gnome.text, gnome.muted, gnome.muted), cardTones(gnome, idle, true, false, true, now))
    }

    @Test fun limitedRowsUseTheLimitedColorEverywhere() {
        assertEquals(CardTones(gnome.limited, gnome.limited, gnome.limited), cardTones(gnome, limited, true, false, false, now))
        assertEquals(CardTones(gnome.limitedPressed, gnome.limitedPressed, gnome.limitedPressed),
            cardTones(gnome, limited, false, false, true, now))
        assertEquals(CardTones(custom.limited, custom.limited, custom.limited),
            cardTones(custom, limited.copy(state = "working"), false, false, false, now))
        // At the reset the row shows its normal text again.
        assertEquals(CardTones(gnome.text, gnome.muted, gnome.muted),
            cardTones(gnome, limited, false, false, false, limited.limitResetsAtMs))
    }

    @Test fun cornerShowsWhatTheDesktopShowsWithoutHover() {
        fun kinds(row: Thread, drawerView: Boolean = false, confirmed: Boolean = false) =
            cornerControls(row, drawerView, confirmed, now).map { it.kind to it.action }
        assertEquals(emptyList<Pair<String, String?>>(), kinds(idle))
        assertEquals(listOf("dot" to "mark-read"), kinds(idle.copy(unread = true)))
        assertEquals(listOf("question" to "mark-read"), kinds(idle.copy(questionAttention = true)))
        val action = idle.copy(state = "waiting", actionRequired = true)
        assertEquals(emptyList<Pair<String, String?>>(), kinds(action.copy(muted = true, actionAttention = false)))
        assertEquals(listOf("question" to "mark-read"), kinds(action.copy(muted = true, actionAttention = true)))
        assertEquals(listOf("question" to "mark-read"), kinds(action.copy(muted = true)))
        assertEquals(listOf("question" to "mark-read"), kinds(action))
        assertEquals(listOf("question" to "mark-read"), kinds(action.copy(actionAttention = true)))
        assertEquals(listOf("question" to null), kinds(action.copy(actionAttention = false)))
        assertEquals(listOf("question" to "mark-read"), kinds(action.copy(actionAttention = false, unread = true)))
        assertEquals("A user action is required in the original app. Mark read in ASB", cornerControls(action, false, false, now).single().label)
        assertEquals("A user action is required in the original app",
            cornerControls(action.copy(actionAttention = false), false, false, now).single().label)
        assertEquals(listOf("stop" to null), kinds(idle.copy(lastOutcome = "stopped")))
        // A usage-limit stop shows the stop square after the reset, and nothing during the countdown.
        assertEquals(listOf("stop" to null), kinds(idle.copy(lastOutcome = "limit", limitResetsAtMs = now - 1_000)))
        assertEquals(emptyList<Pair<String, String?>>(), kinds(idle.copy(lastOutcome = "limit", limitResetsAtMs = now + 3_600_000)))
        val alert = idle.copy(unread = true, alert = true, lastOutcome = "limit")
        assertEquals(listOf("alert" to "mark-read"), kinds(alert))
        assertEquals(CornerControl("alert", "mark-read", "Mark read in ASB"), cornerControls(alert, false, false, now).single())
        assertEquals(listOf("alert" to "mark-read"), kinds(alert.copy(state = "working", discardResult = true)))
        assertEquals(listOf("mark-read", "pin", "drawer-in"), rowMenuActions(alert).map { it.action })
        assertEquals(listOf("pin" to "unpin"), kinds(idle.copy(pinned = true)))
        assertEquals(listOf("dot" to "mark-read", "pin" to "unpin"), kinds(idle.copy(unread = true, pinned = true)))
        // The armed Discard ring shows; the unarmed offer stays in the menu.
        assertEquals(listOf("discard" to "keep-result"), kinds(idle.copy(state = "working", discardResult = true)))
        assertEquals(CornerControl("discard", "keep-result", "Leave unread when done: the dot shows when this task ends"),
            cornerControls(idle.copy(state = "working", discardResult = true), false, false, now).single())
        assertEquals(emptyList<Pair<String, String?>>(), kinds(idle.copy(state = "working")))
        assertEquals(listOf("question" to "mark-read"),
            kinds(idle.copy(state = "working", discardResult = true, questionAttention = true)))
        // A drawer row looks read outside the Drawer view, and shows its Read target inside it.
        val tucked = idle.copy(drawer = true, pinned = true)
        assertEquals(listOf("drawer" to "drawer-out", "pin" to "unpin"), kinds(tucked))
        assertEquals(listOf("drawer" to "drawer-out", "dot" to "mark-read", "pin" to "unpin"), kinds(tucked, drawerView = true))
        // The check replaces the slot for 1.6 s, but never on a Working row without a question.
        assertEquals(listOf("confirmed" to null), kinds(idle, confirmed = true))
        assertEquals(emptyList<Pair<String, String?>>(), kinds(idle.copy(state = "working"), confirmed = true))
        assertEquals(CornerControl("pin", "unpin", "Unpin in ASB"), cornerControls(idle.copy(pinned = true), false, false, now).single())
    }

    @Test fun columnFlowPacksWholeRows() {
        fun pack(count: Int, width: Int, height: Int, rowHeight: Float) =
            packColumns((0 until count).toList(), width, height, rowHeight = rowHeight).let { (columns, capacity, parts) ->
                Triple(columns, capacity, parts.map { it.size })
            }
        assertEquals(Triple(1, 8, listOf(8, 2)), pack(10, 360, 600, 68f))
        assertEquals(Triple(2, 4, listOf(4, 4, 2)), pack(10, 680, 300, 68f))
        assertEquals(Triple(4, 5, listOf(5, 5, 5, 5, 5)), pack(25, 1040, 248, 48f))
        assertEquals(Triple(1, 1, listOf(1, 1, 1)), pack(3, 100, 2, 22f))
        assertEquals(Triple(3, 8, emptyList<Int>()), pack(0, 800, 400, 48f))
        assertEquals(Triple(4, 3, listOf(3, 3, 1)), pack(7, 1080, 248, 68f))
        assertEquals(listOf(listOf(0, 1, 2), listOf(3, 4, 5), listOf(6)), packColumns((0 until 7).toList(), 1080, 248, rowHeight = 68f).parts)
    }

    private val remote = idle.copy(remote = true, machineName = "homeLP")
    private val cli = idle.copy(surface = "cli")

    @Test fun viewOnlyRowsSayWhereTheyRun() {
        assertTrue(isViewOnly(remote))
        assertTrue(isViewOnly(cli))
        assertFalse(isViewOnly(idle))
        assertEquals(R.drawable.ic_machine to "homeLP", rowWhere(remote))
        assertEquals(R.drawable.ic_terminal to "CLI", rowWhere(cli))
        // A remote CLI row names its machine.
        assertEquals(R.drawable.ic_machine to "homeLP", rowWhere(remote.copy(surface = "cli")))
        assertEquals(R.drawable.ic_machine to "another machine", rowWhere(remote.copy(machineName = "")))
        assertEquals(null to "", rowWhere(idle))
    }

    @Test fun anOpenCodeRowOpenInATerminalSaysCliAndStillOpens() {
        val tui = idle.copy(surface = "app", inTerminal = true, canOpen = true)
        assertEquals(R.drawable.ic_terminal to "CLI", rowWhere(tui))
        assertFalse(isViewOnly(tui))
        assertEquals(R.drawable.ic_machine to "homeLP", rowWhere(remote.copy(surface = "app", inTerminal = true)))
        assertEquals(null to "", rowWhere(idle.copy(surface = "app", inTerminal = false)))
    }

    @Test fun viewOnlyToneIsQuietWithNoAttention() {
        assertEquals("", viewOnlyTone(idle))
        assertEquals("rest", viewOnlyTone(remote))
        assertEquals("rest", viewOnlyTone(cli.copy(state = "unknown")))
        assertEquals("quiet", viewOnlyTone(remote.copy(state = "working")))
        assertEquals("rest", viewOnlyTone(remote.copy(state = "waiting")))
        for (row in listOf(remote.copy(unread = true), remote.copy(questionAttention = true), remote.copy(pending = true),
            remote.copy(limitResetsAtMs = now + 60_000))) assertEquals(row.toString(), "", viewOnlyTone(row))
    }

    @Test fun viewOnlyCardsUseTheQuietColorsAndTheLimitWins() {
        val working = remote.copy(state = "working")
        // In both views; a Working row keeps its state color.
        for (comfortable in listOf(true, false)) {
            assertEquals(CardTones(gnome.quietTitle, gnome.quietCaption, gnome.success), cardTones(gnome, working, comfortable, false, false, now))
            assertEquals(CardTones(gnome.quietTitle, gnome.quietCaption, gnome.quietCaption), cardTones(gnome, remote, comfortable, false, false, now))
        }
        assertEquals(CardTones(custom.quietTitle, custom.quietCaption, custom.quietCaption),
            cardTones(custom, cli.copy(state = "waiting"), false, false, false, now))
        assertEquals(CardTones(gnome.limited, gnome.limited, gnome.limited),
            cardTones(gnome, working.copy(limitResetsAtMs = now + 60_000), false, false, false, now))
        // Pressed and the drawer view of a drawer row keep the normal roles.
        assertEquals(CardTones(gnome.text, gnome.muted, gnome.success), cardTones(gnome, working, false, false, true, now))
        assertEquals(CardTones(gnome.text, gnome.muted, gnome.success), cardTones(gnome, working.copy(drawer = true), false, true, false, now))
        // Attention keeps full strength.
        assertEquals(CardTones(gnome.text, gnome.muted, gnome.muted), cardTones(gnome, remote.copy(unread = true), false, false, false, now))
    }

    @Test fun aRemoteWorkingRowHasNoDiscard() {
        val actions = rowMenuActions(remote.copy(state = "working")).map { it.action }
        assertFalse("discard-result" in actions)
        assertTrue("discard-result" in rowMenuActions(idle.copy(state = "working")).map { it.action })
        assertTrue("discard-result" in rowMenuActions(cli.copy(state = "working")).map { it.action })
    }

    @Test fun threadLightMovesEvenlyAndStartsAgainAboveTheLine() {
        val height = 40f
        val tops = (0 until THREAD_STEPS).map { threadLight(it, height).first }
        assertEquals(0f, threadLight(0, height).second, .001f)
        val move = tops[1] - tops[0]
        assertTrue(move > 0)
        tops.zipWithNext().forEach { (a, b) -> assertEquals(move, b - a, .001f) }
        // One more move puts the light just below the line.
        assertEquals(height, tops.last() + move, .001f)
        assertEquals(threadLight(0, height), threadLight(THREAD_STEPS, height))
        // The shared step wraps with no jump in the pulse or in the light.
        assertEquals(0, WORKING_STEPS % WORKING_PULSE_STEPS)
        assertEquals(0, WORKING_STEPS % THREAD_STEPS)
    }

    @Test fun cardTitlesWorkingPulseAndOfflineFreeze() {
        assertEquals("Untitled session", cardTitle(idle.copy(title = " \n\t　")))
        assertEquals("two words", cardTitle(idle.copy(title = "  two \n words ")))
        assertEquals("draft the onboarding email" to "copy", titleLines("draft the onboarding email copy", 27))
        assertEquals(listOf(1f, .85f, .7f, .55f, .4f, .55f, .7f, .85f),
            (0 until 8).map { Math.round(workingSignAlpha(it) * 100) / 100f })
        assertEquals(1f, workingSignAlpha(null), 0f)
        val working = idle.copy(state = "working", workingSinceMs = now - 5 * 60_000)
        assertEquals("5m", workingDuration(working.workingSinceMs, workingClockMs(now + 20 * 60_000, offline = true, now)))
        assertEquals("25m", workingDuration(working.workingSinceMs, workingClockMs(now + 20 * 60_000, offline = false, now)))
        val offlineTone = cardTones(gnome, working, true, false, false, now, offline = true)
        assertEquals(offlineTone.caption, offlineTone.state)
    }

    @Test fun cornerSlotsCompactMarksAndInspectorRules() {
        val failed = idle.copy(title = "fix upload", unread = true, alert = true, lastOutcome = "failed")
        assertEquals(listOf("Failed. Mark read in ASB: fix upload"),
            cornerControls(failed, false, false, now).map { cornerDescription(failed, it) })
        assertFalse(alertIsLimit(failed))
        assertTrue(alertIsLimit(failed.copy(lastOutcome = "limit")))
        assertEquals("Failed", inspectorReason(failed, now))
        val slots = cornerSlots(cornerControls(idle.copy(unread = true), false, false, now))
        assertEquals(listOf("dot", null), slots.map { it?.kind })
        for ((scale, width) in listOf(1f to 48f, .8f to 48f, 1.5f to 72f, 2f to 96f)) {
            assertEquals(width * 2, cornerSlotEnd(slots, 0, scale), 0f)
            assertEquals(width, cornerSlotEnd(slots, 1, scale), 0f)
            assertEquals(width * 2, cornerReserve(slots, scale), 0f)
        }
        assertEquals("Open on studio-pc", openLabel(idle.copy(canOpen = true), "studio-pc"))
        assertEquals("ASB does not open CLI sessions.", openReason(cli))
        assertEquals("A Working session cannot go in the drawer.",
            panelReason(idle.copy(state = "working"), "drawer", rowPanelControls(idle.copy(state = "working"))))
        val safe = IntRect(0, 0, 1000, 2000)
        val low = inspectorPlace(IntOffset(500, 900), IntSize(900, 1500), safe, null)
        assertEquals(low, inspectorPlace(IntOffset(500, 900), IntSize(900, 1300), safe, low))
        assertEquals(CompactMarkStyle(12, 9, gnome.background), compactMarkStyle(idle.copy(questionAttention = true), gnome, false, now))
        assertEquals(CompactMarkStyle(0, 11, gnome.quietCaption),
            compactMarkStyle(idle.copy(state = "waiting", actionRequired = true, actionAttention = false), gnome, false, now))
        assertEquals("Working · 1h05m", compactStateText(idle.copy(state = "working", workingSinceMs = now - 3900_000), now))
        assertEquals("Resets in 1m", compactStateText(limited, now))
        assertEquals(hexColor(gnome.quietCaption), providerMarkTint(gnome, false, false, quiet = true))
        assertEquals(hexColor(gnome.accent), providerMarkTint(gnome, true, true, quiet = true))
    }

    @Test fun pendingMarkSortLegendAndUnknownQuietTone() {
        val rows = listOf(
            idle.copy(id = "dot", pending = true, unread = true),
            idle.copy(id = "alert", pending = true, alert = true),
            idle.copy(id = "q", pending = true, questionAttention = true),
            idle.copy(id = "wq", pending = true, questionAttention = true, state = "working", workingSinceMs = 1),
        )
        assertEquals(listOf("wq", "q", "alert", "dot"), filteredRows(rows, Filter()).map { it.id })
        assertEquals(listOf("Needs your answer or approval", "Waiting for approval, read", "Failed", "Usage limit", "Unread",
            "Mark read when done", "Pinned", "In the drawer", "Muted"), CARD_MARKS.map { it.words })
        val unknown = idle.copy(state = "unknown")
        assertTrue(quietRow(unknown, true, false, now))
        assertFalse(quietRow(unknown.copy(alert = true), true, false, now))
    }

    @Test fun onlyRowsOutOfTheLongestOrderedRunMove() {
        fun moved(before: String, after: String) =
            movedRows(before.withIndex().associate { "${it.value}" to it.index }, after.map { "$it" }).sorted().joinToString("")
        assertEquals("e", moved("abcde", "eabcd"))
        assertEquals("a", moved("abcde", "bcdea"))
        assertEquals("bd", moved("abcdef", "adcefb"))
        // New rows count as moved; removed rows move no other row.
        assertEquals("x", moved("abc", "axbc"))
        assertEquals("", moved("abcde", "bd"))
        assertEquals("", moved("abc", "abc"))
        // The first list, also after an empty one, shows with no motion.
        assertEquals("", moved("", "abc"))
    }
}
