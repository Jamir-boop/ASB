package local.asb.companion

import kotlinx.serialization.encodeToString
import local.asb.companion.data.AsbJson
import local.asb.companion.data.Mark
import local.asb.companion.data.PhoneApproval
import local.asb.companion.data.PhoneQuestion
import local.asb.companion.data.Store
import local.asb.companion.data.Thread
import local.asb.companion.notify.BIT_DONE
import local.asb.companion.notify.BIT_FAILED
import local.asb.companion.notify.BIT_INPUT
import local.asb.companion.notify.Cleared
import local.asb.companion.notify.Event
import local.asb.companion.notify.InputChange
import local.asb.companion.notify.bits
import local.asb.companion.notify.childSpec
import local.asb.companion.notify.cleared
import local.asb.companion.notify.diff
import local.asb.companion.notify.notificationId
import local.asb.companion.notify.notificationTag
import local.asb.companion.notify.update
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Test

class EventsTest {
    private val row = Thread(id = "one")
    private val now = 1_800_000_000_000L
    private val reset = now + 60_000L

    @Test fun eachAttentionFlagSetsItsBit() {
        assertEquals(0, bits(row))
        assertEquals(1, bits(row.copy(completionAttention = true)))
        assertEquals(2, bits(row.copy(failedAttention = true)))
        assertEquals(4, bits(row.copy(questionAttention = true)))
        assertEquals(4, bits(row.copy(actionRequired = true)))
        assertEquals(4, bits(row.copy(actionRequired = true, actionAttention = true)))
        // A read required action plays nothing.
        assertEquals(0, bits(row.copy(actionRequired = true, actionAttention = false)))
        assertEquals(4, bits(row.copy(questionAttention = true, actionRequired = true)))
    }

    @Test fun unrelatedStatusDoesNotSetBits() {
        assertEquals(0, bits(row.copy(
            state = "waiting",
            manualUnread = true, nativeAttention = true,
            unread = true, pending = true, drawer = true, lastOutcome = "failed",
            completionAtMs = 100, failedAtMs = 100,
        )))
    }

    @Test fun firstRunSuppressesExistingAttention() {
        val attention = row.copy(completionAttention = true, failedAttention = true, actionRequired = true)
        assertEquals(emptyList<Event>(), diff(null, listOf(attention)))
        assertEquals(mapOf(row.id to Mark(7, approvalRequestId = "", questionRequestId = "")), update(null, listOf(attention)))
    }

    @Test fun eachNewBitEmitsItsOwnEvent() {
        for ((attention, kind) in listOf(
            row.copy(completionAttention = true) to BIT_DONE,
            row.copy(failedAttention = true) to BIT_FAILED,
            row.copy(questionAttention = true) to BIT_INPUT,
            row.copy(actionRequired = true) to BIT_INPUT,
        )) {
            assertEquals(listOf(Event(attention, kind)), diff(mapOf(row.id to Mark(0)), listOf(attention)))
        }
    }

    private fun approval(id: String) = row.copy(actionRequired = true, approval = PhoneApproval(id, "tool", "Approve?"))

    @Test fun aNewApprovalAlertsAgainOnTheSameNotification() {
        val previous = approval("a")
        val next = approval("b")
        val event = diff(update(null, listOf(previous)), listOf(next)).single()
        assertEquals(Event(next, BIT_INPUT, InputChange.APPROVAL), event)
        assertEquals(notificationTag(previous.key, BIT_INPUT), notificationTag(event.row.key, event.kind))
        assertEquals(notificationId(previous.key, BIT_INPUT), notificationId(event.row.key, event.kind))
        assertFalse(childSpec(event.row, "Test PC", event.inputChange).onlyAlertOnce)
        assertEquals(Mark(BIT_INPUT, approvalRequestId = "b", questionRequestId = ""), update(null, listOf(next))[row.key])
    }

    @Test fun theSameOrEmptyApprovalIdDoesNotAlertAgain() {
        val saved = update(null, listOf(approval("a")))
        for (next in listOf(approval("a"), approval(""), row.copy(actionRequired = true))) {
            assertEquals(emptyList<Event>(), diff(saved, listOf(next)))
        }
        val read = approval("b").copy(actionAttention = false)
        assertEquals(emptyList<Event>(), diff(saved, listOf(read)))
        assertEquals(Cleared(row.key, BIT_INPUT), cleared(saved, listOf(read), "").first())
    }

    @Test fun aNewQuestionOrAnApprovalAfterAQuestionAlertsAgain() {
        val a = row.copy(questionAttention = true, question = PhoneQuestion("a", emptyList()))
        val b = a.copy(question = PhoneQuestion("b", emptyList()))
        assertEquals(listOf(Event(b, BIT_INPUT, InputChange.QUESTION)), diff(update(null, listOf(a)), listOf(b)))
        val next = withQuestion(approval("c"), "b")
        assertEquals(listOf(Event(next, BIT_INPUT, InputChange.APPROVAL)), diff(update(null, listOf(b)), listOf(next)))
    }

    private fun withQuestion(row: Thread, id: String) = row.copy(questionAttention = true,
        question = PhoneQuestion(id, emptyList()), questionText = "Question $id?")

    @Test fun aQuestionCanAppearOrChangeWhileApprovalStaysOpen() {
        val approving = approval("approve")
        val next = withQuestion(approving, "b")
        for (previous in listOf(approving, withQuestion(approving, "a"))) {
            val event = diff(update(null, listOf(previous)), listOf(next)).single()
            assertEquals(Event(next, BIT_INPUT, InputChange.QUESTION), event)
            val words = childSpec(event.row, "Test PC", event.inputChange).words
            assertEquals("Needs your answer · Test PC", words.title)
            assertEquals("Question b?", words.bigText)
        }
        val saved = update(null, listOf(next))
        assertEquals(Mark(BIT_INPUT, approvalRequestId = "approve", questionRequestId = "b"), saved[row.key])
        for (current in listOf(next, approving, withQuestion(approving, ""), withQuestion(row, "b"))) {
            assertEquals(emptyList<Event>(), diff(saved, listOf(current)))
        }
    }

    @Test fun bothNewRequestsShareOneAlertWithBothTitles() {
        val previous = withQuestion(approval("a"), "q1")
        val next = withQuestion(approval("b"), "q2")
        val event = diff(update(null, listOf(previous)), listOf(next)).single()
        assertEquals(Event(next, BIT_INPUT, InputChange.BOTH), event)
        val words = childSpec(event.row, "Test PC", event.inputChange).words
        assertEquals("Waiting for approval · Needs your answer · Test PC", words.title)
        assertEquals("Question q2?", words.bigText)
    }

    @Test fun anOldSingleIdBaselineLearnsBothIdsWithoutPosting() {
        val store = Store(MemoryPreferences(mutableMapOf("token" to "paired")))
        store.saveBaselineIfPaired("paired", """{"one":{"bits":4,"requestId":"a"}}""", "")
        val saved = store.loadBaselineIfPaired("paired", "")
        val current = withQuestion(approval("a"), "q1")
        assertEquals(mapOf(row.key to Mark(BIT_INPUT)), saved)
        assertEquals(emptyList<Event>(), diff(saved, listOf(current)))
        store.saveBaselineIfPaired("paired", AsbJson.encodeToString(update(saved, listOf(current))), "")
        val migrated = store.loadBaselineIfPaired("paired", "")
        assertEquals(mapOf(row.key to Mark(BIT_INPUT, approvalRequestId = "a", questionRequestId = "q1")), migrated)
        val next = withQuestion(current, "q2")
        assertEquals(listOf(Event(next, BIT_INPUT, InputChange.QUESTION)), diff(migrated, listOf(next)))
    }

    @Test fun timedMuteKeepsAttentionSeparateForEachKind() {
        // The PC sends each kind's attention only if its request passes the mute cutoff.
        val previous = withQuestion(approval("a"), "q1").copy(muted = true, mutedAtMs = now, mutedUntilMs = reset,
            questionAttention = false, actionAttention = false)
        val saved = update(null, listOf(previous))
        val newerQuestion = withQuestion(previous, "q2")
        val newerApproval = previous.copy(approval = approval("b").approval, actionAttention = true)
        for ((next, change) in listOf(newerQuestion to InputChange.QUESTION, newerApproval to InputChange.APPROVAL)) {
            val event = diff(saved, listOf(next)).single()
            assertEquals(Event(next, BIT_INPUT, change), event)
            val words = childSpec(event.row, "Test PC", event.inputChange).words
            assertEquals(if (change == InputChange.QUESTION) "Needs your answer · Test PC" else "Waiting for approval · Test PC", words.title)
            assertEquals(if (change == InputChange.QUESTION) "Question q2?" else null, words.bigText)
        }
        val onlyApproval = update(saved, listOf(newerApproval))
        val hiddenReplacement = withQuestion(newerApproval, "q2").copy(questionAttention = false)
        assertEquals(emptyList<Event>(), diff(onlyApproval, listOf(hiddenReplacement)))
        val unmuted = withQuestion(newerApproval, "q2").copy(muted = false)
        assertEquals(listOf(Event(unmuted, BIT_INPUT, InputChange.QUESTION)), diff(onlyApproval, listOf(unmuted)))
    }

    @Test fun newRowsEmitInputThenFailedThenDone() {
        val attention = row.copy(completionAttention = true, failedAttention = true,
            questionAttention = true, actionRequired = true)
        assertEquals(
            listOf(Event(attention, BIT_INPUT), Event(attention, BIT_FAILED), Event(attention, BIT_DONE)),
            diff(mapOf("another" to Mark(7)), listOf(attention)),
        )
    }

    @Test fun onlyRisingBitsEmitEvents() {
        val attention = row.copy(completionAttention = true, failedAttention = true, actionRequired = true)
        assertEquals(listOf(Event(attention, BIT_INPUT), Event(attention, BIT_FAILED)),
            diff(mapOf(row.id to Mark(BIT_DONE)), listOf(attention)))
        assertEquals(emptyList<Event>(), diff(update(null, listOf(attention)), listOf(row)))
    }

    @Test fun archivedRowsHaveNoAttention() {
        val archived = row.copy(archived = true, completionAttention = true,
            failedAttention = true, questionAttention = true, actionRequired = true)
        assertEquals(0, bits(archived))
        assertEquals(emptyList<Event>(), diff(emptyMap(), listOf(archived)))
        assertEquals(mapOf(row.id to Mark(0)), update(null, listOf(archived)))
    }

    @Test fun aNewerCompletionEmitsAgainAndANewerUpdateDoesNot() {
        val done = row.copy(completionAttention = true, completionAtMs = 100)
        val saved = update(null, listOf(done))
        val next = done.copy(completionAtMs = 200)
        assertEquals(listOf(Event(next, BIT_DONE)), diff(saved, listOf(next)))
        assertEquals(emptyList<Event>(), diff(saved, listOf(done.copy(updatedAtMs = 200))))
    }

    @Test fun aNewerFailureEmitsAgain() {
        val failed = row.copy(failedAttention = true, failedAtMs = 100)
        val next = failed.copy(failedAtMs = 200)
        assertEquals(listOf(Event(next, BIT_FAILED)), diff(update(null, listOf(failed)), listOf(next)))
    }

    @Test fun anUnknownSavedTimeOrAClearBitEmitsNoTimeEvent() {
        val done = row.copy(completionAttention = true, completionAtMs = 200)
        assertEquals(emptyList<Event>(), diff(mapOf(row.id to Mark(BIT_DONE)), listOf(done)))
        assertEquals(emptyList<Event>(), diff(mapOf(row.id to Mark(BIT_DONE, 100)), listOf(done.copy(completionAttention = false))))
    }

    @Test fun timedDrawerReturnsTheSameApprovalAsNewInput() {
        val waiting = approval("a").copy(actionAttention = true)
        val tucked = waiting.copy(drawer = true, drawerUntilMs = reset, actionAttention = false)
        val saved = update(null, listOf(waiting))
        assertEquals(emptyList<Event>(), diff(saved, listOf(tucked)))
        assertEquals(listOf(Event(waiting, BIT_INPUT, InputChange.APPROVAL)), diff(update(saved, listOf(tucked)), listOf(waiting)))
    }

    @Test fun drawerInDoesNotEmitAnEvent() {
        val done = row.copy(completionAttention = true, unread = true, pending = true)
        val drawer = done.copy(drawer = true, unread = false, pending = false)
        assertEquals(emptyList<Event>(), diff(update(null, listOf(done)), listOf(drawer)))
        assertEquals(emptyList<Event>(), diff(mapOf(row.id to Mark(0)), listOf(row.copy(drawer = true))))
    }

    @Test fun readThenNewCompletionEmitsAgain() {
        val done = row.copy(completionAttention = true, completionAtMs = 100)
        val read = done.copy(completionAttention = false)
        assertEquals(emptyList<Event>(), diff(update(null, listOf(done)), listOf(read)))
        val next = done.copy(completionAtMs = 200)
        assertEquals(listOf(Event(next, BIT_DONE)), diff(update(null, listOf(read)), listOf(next)))
    }

    @Test fun rowsMissingFromOneUpdateKeepTheirBitsAndDoNotNotifyAgain() {
        val done = row.copy(completionAttention = true)
        val other = Thread(id = "other", actionRequired = true)
        val baseline = update(null, listOf(done, other))
        assertEquals(mapOf(row.id to Mark(BIT_DONE), other.id to Mark(BIT_INPUT, approvalRequestId = "", questionRequestId = "")), baseline)
        // A provider read fails for one scan: the row is missing but keeps its bits.
        val skipped = update(baseline, listOf(other))
        assertEquals(baseline, skipped)
        assertEquals(baseline, update(baseline, emptyList()))
        // When it comes back with the same mark, nothing notifies again.
        assertEquals(emptyList<Event>(), diff(skipped, listOf(done, other)))
    }

    @Test fun aMissingRowWithNoBitLeavesTheMarksAndItsAlertsStayTheSame() {
        val read = Thread(id = "read", completionAtMs = 100, failedAtMs = 100)
        val open = Thread(id = "open", completionAttention = true, completionAtMs = 100)
        val saved = update(null, listOf(read, open, row))
        val next = update(saved, listOf(row))
        // The kept rows stay in their order, so an unchanged list writes nothing.
        assertEquals(listOf("open", "one"), next.keys.toList())
        assertEquals(saved.getValue("open"), next.getValue("open"))
        for (back in listOf(read, read.copy(completionAttention = true, completionAtMs = 200), read.copy(failedAttention = true),
            read.copy(actionRequired = true, approval = PhoneApproval("a", "tool", "Approve?")), open, open.copy(completionAtMs = 200))) {
            assertEquals(diff(saved, listOf(back)), diff(next, listOf(back)))
        }
    }

    @Test fun codexNativeAttentionOnAnIdleRowIsDone() {
        val native = row.copy(state = "idle", nativeAttention = true)
        assertEquals(BIT_DONE, bits(native))
        assertEquals(0, bits(native.copy(state = "working")))
        assertEquals(0, bits(native.copy(archived = true)))
        assertEquals(listOf(Event(native, BIT_DONE)), diff(mapOf(row.id to Mark(0)), listOf(native)))
    }

    @Test fun codexNativeFailureIsFailedOnly() {
        val success = row.copy(state = "idle", nativeAttention = true)
        val failure = success.copy(lastOutcome = "failed")
        assertEquals(listOf(Event(success, BIT_DONE)), diff(mapOf(row.id to Mark(0)), listOf(success)))
        assertEquals(BIT_FAILED, bits(failure))
        assertEquals(listOf(Event(failure, BIT_FAILED)), diff(mapOf(row.id to Mark(0)), listOf(failure)))
        assertEquals(0, bits(failure.copy(state = "working")))
        assertEquals(emptyList<Event>(), diff(mapOf(row.id to Mark(0)), listOf(failure.copy(state = "working"))))
    }

    @Test fun limitedServerAttentionUsesCurrentResultBitsAndNotifiesNewBits() {
        for (kind in listOf(BIT_DONE, BIT_FAILED)) {
            val limited = row.copy(state = "idle", limitResetsAtMs = reset,
                completionAttention = kind == BIT_DONE, failedAttention = kind == BIT_FAILED)
            for (old in 0..3) {
                val baseline = mapOf(row.id to Mark(old))
                val expected = if (old and kind == 0) listOf(Event(limited, kind)) else emptyList()
                assertEquals(expected, diff(baseline, listOf(limited)))
                val saved = update(baseline, listOf(limited))
                assertEquals(mapOf(row.id to Mark(kind)), saved)
                assertEquals(saved, update(saved, listOf(limited)))
            }
        }
    }

    @Test fun firstRunSavesLimitedAttentionAndNewRowsNotifyAtOnceNotAtReset() {
        val limited = row.copy(completionAttention = true, limitResetsAtMs = reset)
        for (baseline in listOf(null, emptyMap(), mapOf("other" to Mark(BIT_FAILED)))) {
            val expected = if (baseline == null) emptyList() else listOf(Event(limited, BIT_DONE))
            assertEquals(expected, diff(baseline, listOf(limited)))
            val saved = update(baseline, listOf(limited))
            assertEquals(BIT_DONE, saved.getValue(row.id).bits)
            assertEquals(emptyList<Event>(), diff(saved, listOf(limited.copy(limitResetsAtMs = 0))))
        }
    }

    @Test fun inputCanClearAndRiseDuringTheLimitAndAtReset() {
        val limited = row.copy(completionAttention = true, limitResetsAtMs = reset)
        val initial = update(mapOf(row.id to Mark(BIT_FAILED)), listOf(limited))
        val input = limited.copy(questionAttention = true)
        assertEquals(listOf(Event(input, BIT_INPUT)), diff(initial, listOf(input)))
        val waiting = update(initial, listOf(input))
        assertEquals(BIT_DONE or BIT_INPUT, waiting.getValue(row.id).bits)
        assertEquals(emptyList<Event>(), diff(waiting, listOf(input)))
        val cleared = update(waiting, listOf(limited))
        assertEquals(BIT_DONE, cleared.getValue(row.id).bits)
        val atReset = input.copy(limitResetsAtMs = 0, questionAttention = false, actionRequired = true)
        assertEquals(listOf(Event(atReset, BIT_INPUT)), diff(cleared, listOf(atReset)))
        assertEquals(mapOf(row.id to Mark(BIT_DONE or BIT_INPUT, approvalRequestId = "", questionRequestId = "")),
            update(cleared, listOf(atReset)))
    }

    @Test fun archivedLimitedRowsClearAllAttention() {
        val limited = row.copy(completionAttention = true, limitResetsAtMs = reset)
        val saved = update(mapOf(row.id to Mark(7)), listOf(limited))
        val archived = limited.copy(archived = true, failedAttention = true, actionRequired = true)
        assertEquals(emptyList<Event>(), diff(saved, listOf(archived)))
        assertEquals(mapOf(row.id to Mark(0)), update(saved, listOf(archived)))
        assertEquals(saved, update(saved, emptyList()))
    }

    @Test fun aLimitStopNotifiesFailedOnceAndTheResetNotifiesNothing() {
        val limited = row.copy(state = "idle", lastOutcome = "limit", failedAttention = true, unread = true,
            alert = true, limitResetsAtMs = reset)
        assertEquals(listOf(Event(limited, BIT_FAILED)), diff(mapOf(row.id to Mark(0)), listOf(limited)))
        val saved = update(mapOf(row.id to Mark(0)), listOf(limited))
        assertEquals(mapOf(row.id to Mark(BIT_FAILED)), saved)
        assertEquals(emptyList<Event>(), diff(saved, listOf(limited)))
        assertEquals(emptyList<Event>(), diff(saved, listOf(limited.copy(limitResetsAtMs = 0))))
    }

    @Test fun nativeAttentionAfterALimitStopIsFailed() {
        val native = row.copy(state = "idle", nativeAttention = true, lastOutcome = "limit")
        assertEquals(BIT_FAILED, bits(native))
        assertEquals(listOf(Event(native, BIT_FAILED)), diff(mapOf(row.id to Mark(0)), listOf(native)))
    }

    @Test fun observedTaskAfterResetCanCompleteNormally() {
        val limited = row.copy(failedAttention = true, limitResetsAtMs = reset)
        val saved = update(mapOf(row.id to Mark(0)), listOf(limited))
        val working = row.copy(state = "working", workingSinceMs = reset + 1)
        assertEquals(emptyList<Event>(), diff(saved, listOf(working)))
        val workingBaseline = update(saved, listOf(working))
        assertEquals(mapOf(row.id to Mark(0)), workingBaseline)
        val done = row.copy(completionAttention = true, completionAtMs = reset + 10_000)
        assertEquals(listOf(Event(done, BIT_DONE)), diff(workingBaseline, listOf(done)))
    }

    @Test fun aCompletionBetweenTheResetAndTheNextPollNotifies() {
        val limited = row.copy(failedAttention = true, limitResetsAtMs = reset)
        val saved = update(mapOf(row.id to Mark(0)), listOf(limited))
        val done = row.copy(completionAttention = true, completionAtMs = reset + 10_000)
        assertEquals(listOf(Event(done, BIT_DONE)), diff(saved, listOf(done)))
        assertEquals(mapOf(row.id to Mark(BIT_DONE, reset + 10_000)), update(saved, listOf(done)))
    }

    @Test fun theBaselineUsesTheGlobalIdSoAnotherEngineDoesNotPostAgain() {
        // The same session on the paired PC and as a remote row of another engine has two row IDs and one key.
        val local = Thread(id = "codex:1", globalId = "aaaaaaaaaaaaaaaa:codex:1", completionAttention = true)
        val remote = local.copy(id = "m:aaaaaaaaaaaaaaaa:codex:1", remote = true)
        val seen = update(mapOf(local.key to Mark(0)), listOf(local))
        assertEquals(mapOf("aaaaaaaaaaaaaaaa:codex:1" to Mark(BIT_DONE)), seen)
        assertEquals(emptyList<Event>(), diff(seen, listOf(remote)))
        assertEquals(seen, update(seen, listOf(remote)))
        // An older PC sends no globalId: the key is the row ID.
        assertEquals(mapOf("old" to Mark(BIT_DONE)), update(null, listOf(Thread(id = "old", completionAttention = true))))
    }

    private val all = listOf(BIT_INPUT, BIT_FAILED, BIT_DONE)

    // The kinds that the cancel list names for the row "one". [engine] is the engine of the read ("" is the paired PC).
    private fun cancelled(baseline: Map<String, Mark>?, vararg rows: Thread, engine: String = "", nowMs: Long = now) =
        cleared(baseline, rows.toList(), engine).filter { it.key == row.id }.map { it.kind }

    @Test fun aReadRowCancelsItsNotificationAndAnUnreadMarkDoesNot() {
        val done = row.copy(completionAttention = true)
        assertEquals(listOf(BIT_INPUT, BIT_FAILED), cancelled(update(null, listOf(done)), done))
        assertEquals(all, cancelled(mapOf(row.id to Mark(BIT_DONE)), row))
    }

    @Test fun theCancelListDoesNotNeedABitChange() {
        // The open screen saves the cleared bit before the service reads: the old bit is already clear, and the cancel still comes.
        for (old in listOf(0, BIT_DONE, BIT_DONE or BIT_FAILED or BIT_INPUT)) {
            assertEquals(all, cancelled(mapOf(row.id to Mark(old)), row))
        }
        assertEquals(listOf(BIT_INPUT, BIT_FAILED), cancelled(emptyMap(), row.copy(completionAttention = true)))
    }

    @Test fun onlyTheClearedKindIsInTheCancelList() {
        val marked = row.copy(completionAttention = true, failedAttention = true)
        val baseline = update(null, listOf(marked.copy(actionRequired = true)))
        assertEquals(listOf(BIT_INPUT), cancelled(baseline, marked))
        assertEquals(listOf(BIT_FAILED), cancelled(baseline, marked.copy(failedAttention = false, actionRequired = true)))
    }

    @Test fun theCancelListUsesTheRowKey() {
        val local = Thread(id = "codex:1", globalId = "aaaaaaaaaaaaaaaa:codex:1")
        assertEquals(all.map { Cleared("aaaaaaaaaaaaaaaa:codex:1", it) }, cleared(mapOf(local.key to Mark(BIT_DONE)), listOf(local), ""))
    }

    @Test fun readingALimitedRowCancelsItsFailedNotification() {
        val limited = row.copy(state = "idle", lastOutcome = "limit", failedAttention = true, limitResetsAtMs = reset)
        assertEquals(listOf(BIT_INPUT, BIT_DONE), cancelled(mapOf(row.id to Mark(BIT_FAILED)), limited))
        assertEquals(all, cancelled(mapOf(row.id to Mark(BIT_FAILED)), limited.copy(failedAttention = false)))
    }

    @Test fun aRowMissingFromTheUpdateKeepsItsNotifications() {
        val other = Thread(id = "other", actionRequired = true)
        val baseline = mapOf(row.id to Mark(BIT_DONE), other.id to Mark(BIT_INPUT))
        val list = cleared(baseline, listOf(other), "")
        assertEquals(listOf(Cleared(other.id, BIT_FAILED), Cleared(other.id, BIT_DONE)), list)
        assertEquals(emptyList<Cleared>(), cleared(baseline, emptyList(), ""))
    }

    @Test fun anArchivedRowCancelsAllKinds() {
        val archived = row.copy(archived = true, completionAttention = true,
            failedAttention = true, questionAttention = true, actionRequired = true)
        assertEquals(all, cancelled(mapOf(row.id to Mark(7)), archived))
    }

    @Test fun aRemoteRowCancelsOnlyOnAReadOfThePairedPc() {
        val remote = row.copy(remote = true)
        val baseline = mapOf(row.id to Mark(BIT_DONE))
        // The paired PC marks its remote rows with its own tracker, so its clear bits are true.
        assertEquals(all, cancelled(baseline, remote))
        // Another engine starts a remote row that it sees for the first time with no mark, so its clear bits prove nothing.
        assertEquals(emptyList<Int>(), cancelled(baseline, remote, engine = "aaaaaaaaaaaaaaaa"))
        // A local row of that engine has the marks of that engine.
        assertEquals(all, cancelled(baseline, row, engine = "aaaaaaaaaaaaaaaa"))
    }

    @Test fun aFirstRunCancelsNothing() {
        assertEquals(emptyList<Cleared>(), cleared(null, listOf(row), ""))
        assertEquals(emptyList<Cleared>(), cleared(null, listOf(row.copy(remote = true)), "aaaaaaaaaaaaaaaa"))
    }
}
