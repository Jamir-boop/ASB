package local.asb.companion

import local.asb.companion.data.Dashboard
import local.asb.companion.data.PhoneApproval
import local.asb.companion.data.Thread
import local.asb.companion.net.DashboardResult
import local.asb.companion.notify.LiveBadge
import local.asb.companion.notify.LiveChip
import local.asb.companion.notify.LiveRequestWindow
import local.asb.companion.notify.LiveUpdate
import local.asb.companion.notify.liveBadge
import local.asb.companion.notify.liveIntervalMs
import local.asb.companion.notify.liveLines
import local.asb.companion.notify.liveOfflineText
import local.asb.companion.notify.liveText
import local.asb.companion.notify.liveTitle
import local.asb.companion.notify.newlyDone
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class LiveNotificationTest {
    private val now = 1_800_000_000_000L

    private fun row(id: String, state: String = "idle", pending: Boolean = false, archived: Boolean = false, title: String = "Task $id") =
        Thread(id = id, state = state, pending = pending, archived = archived, title = title)

    @Test fun titleCountsUnarchivedPendingAndWorkingRowsWithNoTotal() {
        assertEquals("0 pending · 0 working", liveTitle(emptyList()))
        assertEquals("2 pending", liveTitle(listOf(row("a", pending = true), row("b", pending = true))))
        assertEquals("1 working", liveTitle(listOf(row("a", "working"))))
        assertEquals("1 pending · 1 working", liveTitle(listOf(row("a", "working", pending = true))))
        assertEquals("1 pending · 1 working", liveTitle(listOf(
            row("a", "working"), row("b", pending = true),
            row("c", "working", pending = true, archived = true),
        )))
    }

    @Test fun linesListPendingThenWorkingWithOverflows() {
        assertEquals(listOf("No session is working."), liveLines(listOf(row("a"), row("b", "working", archived = true))))
        assertEquals("No session is working.", liveText(liveLines(emptyList())))
        assertEquals(listOf("Working: Task a, Untitled session"), liveLines(listOf(
            row("a", "working"), Thread(id = "b", state = "working", projectName = "proj"), row("d", "waiting"),
        )))
        val pending = (1..5).map { row("p$it", pending = true).copy(updatedAtMs = 100L - it) }
        val working = (1..4).map { row("w$it", "working") }
        val lines = liveLines(pending + working)
        assertEquals(listOf("Pending: Task p1, Task p2, Task p3, +2 more", "Working: Task w1, Task w2, +2 more"), lines)
        assertEquals("Pending: Task p1, Task p2, Task p3, +2 more · Working: Task w1, Task w2, +2 more", liveText(lines))
        // A pending row that works is listed once, with the pending titles.
        assertEquals(listOf("Pending: Task both", "Working: Task w1"),
            liveLines(listOf(row("w1", "working"), row("both", "working", pending = true))))
    }

    @Test fun intervalWithWorkingRowsAndNetworkChanges() {
        assertEquals(5_000L, liveIntervalMs(listOf(row("a", "working")), offline = false))
        assertEquals(30_000L, liveIntervalMs(listOf(row("a", "working", archived = true), row("b")), offline = false))
        assertEquals(30_000L, liveIntervalMs(null, offline = false))
        assertEquals(30_000L, liveIntervalMs(listOf(row("a", "working")), offline = true))
        // One quick retry after a network change, for a VPN that needs a few seconds.
        assertEquals(3_000L, liveIntervalMs(null, offline = true, afterNetworkChange = true))
        assertEquals(5_000L, liveIntervalMs(listOf(row("a", "working")), offline = false, afterNetworkChange = true))
    }

    @Test fun offlinePausesGrowAfterThreeTriesUpToTwoMinutes() {
        assertEquals(listOf(30_000L, 30_000L, 30_000L, 60_000L, 120_000L, 120_000L),
            (1..6).map { liveIntervalMs(null, offline = true, failures = it) })
        assertEquals(3_000L, liveIntervalMs(null, offline = true, afterNetworkChange = true, failures = 6))
    }

    @Test fun intervalIsShortForLessThanAMinuteAfterANewRequest() {
        val idle = listOf(row("a"))
        assertEquals(5_000L, liveIntervalMs(idle, offline = false, requestAgeMs = 10_000))
        assertEquals(5_000L, liveIntervalMs(idle, offline = false, requestAgeMs = 59_900))
        assertEquals(30_000L, liveIntervalMs(idle, offline = false, requestAgeMs = 60_000))
        assertEquals(30_000L, liveIntervalMs(idle, offline = false, requestAgeMs = 60_100))
        assertEquals(30_000L, liveIntervalMs(idle, offline = true, requestAgeMs = 10_000))
        assertEquals(3_000L, liveIntervalMs(idle, offline = true, afterNetworkChange = true, requestAgeMs = 10_000))
    }

    private fun fetched(vararg ids: String) = DashboardResult.Fetched(Dashboard(threads = ids.map {
        row(it, "waiting", pending = true).copy(approval = PhoneApproval(it, "tool", "Approve?"))
    }), etag = null)

    @Test fun aNewIdInAnyRowRestartsTheWindow() {
        val window = LiveRequestWindow()
        window.observe(fetched("a"), 1_000)
        window.observe(fetched("a", "b"), 51_000)
        assertEquals(10_100L, window.ageMs(61_100))
    }

    @Test fun theWindowComparesOnlyWithTheLastGoodRead() {
        val window = LiveRequestWindow()
        window.observe(fetched("a"), 1_000)
        window.observe(fetched("a"), 51_000)
        assertEquals(60_100L, window.ageMs(61_100))
        window.observe(fetched(), 71_000)
        window.observe(fetched("a"), 81_000)
        assertEquals(100L, window.ageMs(81_100))
    }

    @Test fun aNotModifiedReplyKeepsTheWindowAndThePreviousIds() {
        val window = LiveRequestWindow()
        window.observe(fetched("a"), 1_000)
        window.observe(DashboardResult.NotModified, 51_000)
        window.observe(fetched("a"), 56_000)
        assertEquals(60_100L, window.ageMs(61_100))
    }

    @Test fun offlineTextUsesTheIdleAge() {
        assertEquals("Offline", liveOfflineText(0, now))
        assertEquals("Offline · last update just now", liveOfflineText(now - 30_000, now))
        assertEquals("Offline · last update 5m ago", liveOfflineText(now - 300_000, now))
        assertEquals("Offline · last update 2h ago", liveOfflineText(now - 7_200_000, now))
    }

    @Test fun badgeShowsDoneFirstThenThePendingCountThenTheWorkingCount() {
        // The Done flash wins over the pending rows.
        assertEquals(LiveBadge(LiveChip.DONE, "Done"), liveBadge(listOf(row("a", pending = true)), doneFlash = true))
        // One pending row asks a question, so the chip shows the input icon with the pending count.
        assertEquals(LiveBadge(LiveChip.INPUT, "2"), liveBadge(listOf(
            row("a", pending = true).copy(questionAttention = true), row("b", pending = true),
        ), doneFlash = false))
        // A pending row with only a result shows the pending icon, and pending wins over working.
        assertEquals(LiveBadge(LiveChip.PENDING, "1"), liveBadge(listOf(
            row("a", pending = true).copy(completionAttention = true), row("b", "working"),
        ), doneFlash = false))
        // Without a pending row the chip counts the unarchived working rows.
        assertEquals(LiveBadge(LiveChip.WORKING, "2"), liveBadge(listOf(
            row("a", "working"), row("b", "working"), row("c", "working", archived = true),
        ), doneFlash = false))
        assertNull(liveBadge(listOf(row("a"), row("b", "waiting")), doneFlash = false))
        assertNull(liveBadge(emptyList(), doneFlash = false))
    }

    @Test fun badgeIgnoresArchivedRows() {
        val archived = row("a", "working", pending = true, archived = true).copy(questionAttention = true)
        assertNull(liveBadge(listOf(archived), doneFlash = false))
        assertEquals(LiveBadge(LiveChip.WORKING, "1"), liveBadge(listOf(archived, row("b", "working")), doneFlash = false))
    }

    @Test fun newlyDoneNeedsAResultThatThePreviousListDidNotHave() {
        val done = row("a").copy(completionAttention = true)
        // The first update has nothing to compare with.
        assertFalse(newlyDone(null, LiveUpdate(listOf(done), now, "")))
        assertTrue(newlyDone(LiveUpdate(listOf(row("a")), now, ""), LiveUpdate(listOf(done), now, "")))
        // A result that was already there is not new.
        assertFalse(newlyDone(LiveUpdate(listOf(done), now, ""), LiveUpdate(listOf(done), now, "")))
        // A row that is new in the list is not a new result.
        assertFalse(newlyDone(LiveUpdate(listOf(row("b")), now, ""), LiveUpdate(listOf(done), now, "")))
        // A done row that became archived has no Done mark any more.
        assertFalse(newlyDone(LiveUpdate(listOf(done), now, ""), LiveUpdate(listOf(done.copy(archived = true)), now, "")))
    }

    @Test fun newlyDoneSkipsAUsageLimitStop() {
        // A usage-limit stop ends the turn as a result, but diff() posts no Done for it.
        val limited = row("a", "idle").copy(completionAttention = true, limitResetsAtMs = now + 3_600_000)
        assertFalse(newlyDone(LiveUpdate(listOf(row("a", "working")), now, ""), LiveUpdate(listOf(limited), now, "")))
    }

    @Test fun newlyDoneSkipsTheFirstResultAfterALimitReset() {
        // diff() also posts no Done for the first return of the mark after the reset.
        val limited = row("a").copy(completionAttention = false, limitResetsAtMs = now + 1_000)
        assertFalse(newlyDone(LiveUpdate(listOf(limited), now, ""),
            LiveUpdate(listOf(limited.copy(completionAttention = true)), now + 2_000, "")))
    }

    @Test fun newlyDoneSkipsAChangeOfEngine() {
        // The read marks are per engine: a row that the new engine has unread is not a new result.
        val done = listOf(row("a").copy(completionAttention = true))
        assertFalse(newlyDone(LiveUpdate(listOf(row("a")), now, ""), LiveUpdate(done, now, "m1")))
        assertTrue(newlyDone(LiveUpdate(listOf(row("a")), now, "m1"), LiveUpdate(done, now, "m1")))
    }

    @Test fun newlyDoneCountsANewerCompletionOfADoneRow() {
        val done = row("a").copy(completionAttention = true, completionAtMs = 100)
        assertTrue(newlyDone(LiveUpdate(listOf(done), now, ""), LiveUpdate(listOf(done.copy(completionAtMs = 200)), now, "")))
        assertFalse(newlyDone(LiveUpdate(listOf(done), now, ""), LiveUpdate(listOf(done), now, "")))
    }
}
