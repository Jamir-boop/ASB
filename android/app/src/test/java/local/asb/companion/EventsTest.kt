package local.asb.companion

import local.asb.companion.data.Mark
import local.asb.companion.data.PhoneApproval
import local.asb.companion.data.PhoneQuestion
import local.asb.companion.data.Thread
import local.asb.companion.notify.BIT_DONE
import local.asb.companion.notify.BIT_FAILED
import local.asb.companion.notify.BIT_INPUT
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

    @Test fun onlyNeedsInputAlerts() {
        for (attention in listOf(row.copy(questionAttention = true), row.copy(actionRequired = true))) {
            assertEquals(listOf(Event(attention)), diff(mapOf(row.id to Mark(0)), listOf(attention)))
        }
        val result = row.copy(completionAttention = true, failedAttention = true, completionAtMs = 200, failedAtMs = 200)
        assertEquals(emptyList<Event>(), diff(mapOf(row.id to Mark(0)), listOf(result)))
    }

    private fun approval(id: String) = row.copy(actionRequired = true, approval = PhoneApproval(id, "tool", "Approve?"))

    @Test fun aNewApprovalAlertsAgainOnTheSameNotification() {
        val previous = approval("a")
        val next = approval("b")
        val event = diff(update(null, listOf(previous)), listOf(next)).single()
        assertEquals(Event(next, InputChange.APPROVAL), event)
        assertEquals(notificationTag(previous.key), notificationTag(event.row.key))
        assertEquals(notificationId(previous.key), notificationId(event.row.key))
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
        assertEquals(row.key, cleared(saved, listOf(read), "").single())
    }

    @Test fun aNewQuestionOrAnApprovalAfterAQuestionAlertsAgain() {
        val a = row.copy(questionAttention = true, question = PhoneQuestion("a", emptyList()))
        val b = a.copy(question = PhoneQuestion("b", emptyList()))
        assertEquals(listOf(Event(b, InputChange.QUESTION)), diff(update(null, listOf(a)), listOf(b)))
        val next = withQuestion(approval("c"), "b")
        assertEquals(listOf(Event(next, InputChange.APPROVAL)), diff(update(null, listOf(b)), listOf(next)))
    }

    private fun withQuestion(row: Thread, id: String) = row.copy(questionAttention = true,
        question = PhoneQuestion(id, emptyList()), questionText = "Question $id?")

    @Test fun aQuestionCanAppearOrChangeWhileApprovalStaysOpen() {
        val approving = approval("approve")
        val next = withQuestion(approving, "b")
        for (previous in listOf(approving, withQuestion(approving, "a"))) {
            val event = diff(update(null, listOf(previous)), listOf(next)).single()
            assertEquals(Event(next, InputChange.QUESTION), event)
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
        assertEquals(Event(next, InputChange.BOTH), event)
        val words = childSpec(event.row, "Test PC", event.inputChange).words
        assertEquals("Waiting for approval · Needs your answer · Test PC", words.title)
        assertEquals("Question q2?", words.bigText)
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
            assertEquals(Event(next, change), event)
            val words = childSpec(event.row, "Test PC", event.inputChange).words
            assertEquals(if (change == InputChange.QUESTION) "Needs your answer · Test PC" else "Waiting for approval · Test PC", words.title)
            assertEquals(if (change == InputChange.QUESTION) "Question q2?" else null, words.bigText)
        }
        val onlyApproval = update(saved, listOf(newerApproval))
        val hiddenReplacement = withQuestion(newerApproval, "q2").copy(questionAttention = false)
        assertEquals(emptyList<Event>(), diff(onlyApproval, listOf(hiddenReplacement)))
        val unmuted = withQuestion(newerApproval, "q2").copy(muted = false)
        assertEquals(listOf(Event(unmuted, InputChange.QUESTION)), diff(onlyApproval, listOf(unmuted)))
    }

    @Test fun onlyARisingInputBitAlerts() {
        val attention = row.copy(completionAttention = true, failedAttention = true, actionRequired = true)
        assertEquals(listOf(Event(attention)), diff(mapOf(row.id to Mark(BIT_DONE)), listOf(attention)))
        assertEquals(emptyList<Event>(), diff(update(null, listOf(attention)), listOf(row)))
    }

    @Test fun archivedRowsHaveNoAttention() {
        val archived = row.copy(archived = true, completionAttention = true,
            failedAttention = true, questionAttention = true, actionRequired = true)
        assertEquals(0, bits(archived))
        assertEquals(emptyList<Event>(), diff(emptyMap(), listOf(archived)))
        assertEquals(mapOf(row.id to Mark(0)), update(null, listOf(archived)))
    }

    @Test fun timedDrawerReturnsTheSameApprovalAsNewInput() {
        val waiting = approval("a").copy(actionAttention = true)
        val tucked = waiting.copy(drawer = true, drawerUntilMs = reset, actionAttention = false)
        val saved = update(null, listOf(waiting))
        assertEquals(emptyList<Event>(), diff(saved, listOf(tucked)))
        assertEquals(listOf(Event(waiting, InputChange.APPROVAL)), diff(update(saved, listOf(tucked)), listOf(waiting)))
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

    @Test fun codexNativeAttentionOnAnIdleRowIsItsResult() {
        val native = row.copy(state = "idle", nativeAttention = true)
        assertEquals(BIT_DONE, bits(native))
        for (outcome in listOf("failed", "limit")) assertEquals(BIT_FAILED, bits(native.copy(lastOutcome = outcome)))
        assertEquals(0, bits(native.copy(state = "working")))
        assertEquals(0, bits(native.copy(state = "working", lastOutcome = "failed")))
        assertEquals(0, bits(native.copy(archived = true)))
    }

    @Test fun inputCanClearAndRiseDuringTheLimitAndAtReset() {
        val limited = row.copy(completionAttention = true, limitResetsAtMs = reset)
        val initial = update(mapOf(row.id to Mark(BIT_FAILED)), listOf(limited))
        val input = limited.copy(questionAttention = true)
        assertEquals(listOf(Event(input)), diff(initial, listOf(input)))
        val waiting = update(initial, listOf(input))
        assertEquals(BIT_DONE or BIT_INPUT, waiting.getValue(row.id).bits)
        assertEquals(emptyList<Event>(), diff(waiting, listOf(input)))
        val cleared = update(waiting, listOf(limited))
        assertEquals(BIT_DONE, cleared.getValue(row.id).bits)
        val atReset = input.copy(limitResetsAtMs = 0, questionAttention = false, actionRequired = true)
        assertEquals(listOf(Event(atReset)), diff(cleared, listOf(atReset)))
        assertEquals(mapOf(row.id to Mark(BIT_DONE or BIT_INPUT, approvalRequestId = "", questionRequestId = "")),
            update(cleared, listOf(atReset)))
    }

    @Test fun theBaselineUsesTheGlobalIdSoAnotherEngineDoesNotPostAgain() {
        // The same session on the paired PC and as a remote row of another engine has two row IDs and one key.
        val local = Thread(id = "codex:1", globalId = "aaaaaaaaaaaaaaaa:codex:1", actionRequired = true)
        val remote = local.copy(id = "m:aaaaaaaaaaaaaaaa:codex:1", remote = true)
        val seen = update(mapOf(local.key to Mark(0)), listOf(local))
        assertEquals(setOf("aaaaaaaaaaaaaaaa:codex:1"), seen.keys)
        assertEquals(emptyList<Event>(), diff(seen, listOf(remote)))
        assertEquals(seen, update(seen, listOf(remote)))
        // An older PC sends no globalId: the key is the row ID.
        assertEquals(setOf("old"), update(null, listOf(Thread(id = "old", actionRequired = true))).keys)
    }

    @Test fun aRowThatNeedsNoInputCancelsItsNotification() {
        // The open screen can save the cleared bit before the service reads: the old bit is already clear, and the cancel still comes.
        for (old in listOf(0, BIT_DONE, BIT_INPUT)) {
            val baseline = mapOf(row.id to Mark(old))
            assertEquals(listOf(row.id), cleared(baseline, listOf(row), ""))
            assertEquals(listOf(row.id), cleared(baseline, listOf(row.copy(completionAttention = true)), ""))
            assertEquals(listOf(row.id), cleared(baseline, listOf(row.copy(archived = true, questionAttention = true)), ""))
            assertEquals(emptyList<String>(), cleared(baseline, listOf(row.copy(questionAttention = true)), ""))
        }
    }

    @Test fun theCancelListUsesTheRowKey() {
        val local = Thread(id = "codex:1", globalId = "aaaaaaaaaaaaaaaa:codex:1")
        assertEquals(listOf("aaaaaaaaaaaaaaaa:codex:1"), cleared(mapOf(local.key to Mark(BIT_INPUT)), listOf(local), ""))
    }

    @Test fun aRowMissingFromTheUpdateKeepsItsNotification() {
        val baseline = mapOf(row.id to Mark(BIT_INPUT), "other" to Mark(BIT_INPUT))
        assertEquals(listOf("other"), cleared(baseline, listOf(Thread(id = "other")), ""))
        assertEquals(emptyList<String>(), cleared(baseline, emptyList(), ""))
    }

    @Test fun aRemoteRowCancelsOnlyOnAReadOfThePairedPc() {
        val remote = row.copy(remote = true)
        val baseline = mapOf(row.id to Mark(BIT_INPUT))
        // The paired PC marks its remote rows with its own tracker, so its clear bits are true.
        assertEquals(listOf(row.id), cleared(baseline, listOf(remote), ""))
        // Another engine starts a remote row that it sees for the first time with no mark, so its clear bits prove nothing.
        assertEquals(emptyList<String>(), cleared(baseline, listOf(remote), "aaaaaaaaaaaaaaaa"))
        // A local row of that engine has the marks of that engine.
        assertEquals(listOf(row.id), cleared(baseline, listOf(row), "aaaaaaaaaaaaaaaa"))
    }

    @Test fun aFirstRunCancelsNothing() {
        assertEquals(emptyList<String>(), cleared(null, listOf(row), ""))
        assertEquals(emptyList<String>(), cleared(null, listOf(row.copy(remote = true)), "aaaaaaaaaaaaaaaa"))
    }
}
