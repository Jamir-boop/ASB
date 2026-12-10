package local.asb.companion

import android.app.Notification
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.JsonObject
import local.asb.companion.data.AsbJson
import local.asb.companion.data.Dashboard
import local.asb.companion.data.Mark
import local.asb.companion.data.Thread
import local.asb.companion.notify.ActiveChild
import local.asb.companion.notify.BIT_DONE
import local.asb.companion.notify.BIT_FAILED
import local.asb.companion.notify.BIT_INPUT
import local.asb.companion.notify.InputChange
import local.asb.companion.notify.NotificationRow
import local.asb.companion.notify.NotificationWords
import local.asb.companion.notify.PUBLIC_WORDS
import local.asb.companion.notify.Repost
import local.asb.companion.notify.actionExtras
import local.asb.companion.notify.actionOpened
import local.asb.companion.notify.channelFor
import local.asb.companion.notify.childSpec
import local.asb.companion.notify.diff
import local.asb.companion.notify.mergeActionBaseline
import local.asb.companion.notify.notificationCategory
import local.asb.companion.notify.notificationId
import local.asb.companion.notify.notificationRow
import local.asb.companion.notify.notificationTag
import local.asb.companion.notify.notificationWords
import local.asb.companion.notify.publicWords
import local.asb.companion.notify.shouldPost
import local.asb.companion.notify.summaryText
import local.asb.companion.notify.textOffReposts
import local.asb.companion.notify.update
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class NotificationActionsTest {
    @Test fun openRequiresJsonBooleanTrue() {
        for (value in listOf("false", "\"true\"", "\"false\"", "1", "null", "{}", "[]")) {
            assertFalse(actionOpened(AsbJson.parseToJsonElement("{\"opened\":$value}") as JsonObject))
        }
        assertFalse(actionOpened(JsonObject(emptyMap())))
        assertTrue(actionOpened(AsbJson.parseToJsonElement("{\"opened\":true}") as JsonObject))
    }

    @Test fun actionReadKeepsOtherRowsAndAllowsTheNextCompletion() {
        val old = mapOf("read" to Mark(BIT_DONE), "other" to Mark(BIT_FAILED))
        val baseline = mergeActionBaseline(old, Thread(id = "read"))!!
        assertEquals(mapOf("read" to Mark(0), "other" to Mark(BIT_FAILED)), baseline)
        val completed = Thread(id = "read", completionAttention = true)
        assertEquals(listOf(BIT_DONE), diff(baseline, listOf(completed)).map { it.kind })
        assertNull(mergeActionBaseline(null, completed))
    }

    @Test fun actionReadOfALimitedRowClearsItsBitAndTheResetNotifiesNothing() {
        val limited = Thread(id = "read", failedAttention = true, lastOutcome = "limit", limitResetsAtMs = 2000)
        val before = update(null, listOf(limited, Thread(id = "other", failedAttention = true)))
        val read = limited.copy(failedAttention = false)
        val after = mergeActionBaseline(before, read)!!
        assertEquals(mapOf("read" to Mark(0), "other" to Mark(BIT_FAILED)), after)
        assertTrue(diff(after, listOf(read.copy(limitResetsAtMs = 0))).isEmpty())
    }

    @Test fun actionMergeNeverAddsABit() {
        val old = mapOf("row" to Mark(BIT_DONE))
        val grown = Thread(id = "row", completionAttention = true, failedAttention = true, questionAttention = true)
        val merged = mergeActionBaseline(old, grown)!!
        assertEquals(BIT_DONE, merged["row"]?.bits)
        assertEquals(listOf(BIT_INPUT, BIT_FAILED), diff(merged, listOf(grown)).map { it.kind })
        assertEquals(0, mergeActionBaseline(emptyMap(), grown)!!["row"]?.bits)
        val limited = grown.copy(limitResetsAtMs = 2000)
        assertEquals(BIT_DONE, mergeActionBaseline(old, limited)!!["row"]?.bits)
    }

    @Test fun manualCheckPostsWhileTheAppIsResumed() {
        assertTrue(shouldPost(manual = true, resumed = true))
        assertTrue(shouldPost(manual = false, resumed = false))
        assertFalse(shouldPost(manual = false, resumed = true))
    }

    @Test fun stableIdsKeepHashCollisionsSeparateByTag() {
        assertEquals("row:1".hashCode(), notificationId("row", BIT_DONE))
        assertEquals("row:4", notificationTag("row", BIT_INPUT))
        assertEquals(notificationId("Aa", BIT_DONE), notificationId("BB", BIT_DONE))
        assertFalse(notificationTag("Aa", BIT_DONE) == notificationTag("BB", BIT_DONE))
    }

    @Test fun actionExtrasNameTheRowOnItsEngineAndTheKeyOnEveryEngine() {
        val row = Thread(id = "m:bbbbbbbbbbbbbbbb:codex:1", globalId = "aaaaaaaaaaaaaaaa:codex:1")
        assertEquals(mapOf("id" to row.id, "key" to row.key, "engine" to "bbbbbbbbbbbbbbbb", "action" to "mark-read", "kind" to BIT_DONE,
            "notificationId" to notificationId("aaaaaaaaaaaaaaaa:codex:1", BIT_DONE), "deviceId" to "012345abcdef"),
            actionExtras(row, BIT_DONE, "mark-read", "bbbbbbbbbbbbbbbb", "012345abcdef"))
        assertEquals(NotificationRow(row.id, row.key, "bbbbbbbbbbbbbbbb"), notificationRow(row.id, row.key, "bbbbbbbbbbbbbbbb"))
        assertEquals(NotificationRow("codex:1", "codex:1", ""), notificationRow("codex:1", null, null))
        assertNull(notificationRow("", "key", ""))
    }

    @Test fun actionMergeKeepsTheOldTimesAndRequestIds() {
        val old = mapOf("row" to Mark(BIT_DONE or BIT_FAILED or BIT_INPUT, 100, 200, "approval", "question"))
        val read = Thread(id = "row", completionAtMs = 300, failedAtMs = 400)
        assertEquals(mapOf("row" to Mark(0, 100, 200, "approval", "question")), mergeActionBaseline(old, read))
    }

    @Test fun actionBaselineMergesByKey() {
        val row = Thread(id = "m:bbbbbbbbbbbbbbbb:codex:1", globalId = "aaaaaaaaaaaaaaaa:codex:1")
        assertEquals(mapOf("aaaaaaaaaaaaaaaa:codex:1" to Mark(0)), mergeActionBaseline(mapOf("aaaaaaaaaaaaaaaa:codex:1" to Mark(BIT_DONE)), row))
    }

    @Test fun notificationWordsPublicPrivacySummaryAndBaseline() {
        val question = "Should the retry button keep the old order ID?"
        val row = Thread(id = "cl-1", title = "checkout-flow:  wire the retry button", projectName = "checkout-flow",
            machineName = "studio-pc", sourceLabel = "Claude", questionAttention = true, questionText = question)
        assertEquals(NotificationWords("Needs your answer · studio-pc", "checkout-flow: wire the retry button", "Claude", question),
            notificationWords(row, BIT_INPUT, "studio-pc"))
        assertEquals("Waiting for approval · studio-pc", notificationWords(row.copy(actionRequired = true), BIT_INPUT, "studio-pc").title)
        assertEquals("Failed · studio-pc", notificationWords(row.copy(lastOutcome = "failed"), BIT_FAILED, "studio-pc").title)
        assertEquals("Usage limit · studio-pc", notificationWords(row.copy(lastOutcome = "limit"), BIT_FAILED, "studio-pc").title)
        assertEquals("Done · travel-laptop", notificationWords(row.copy(remote = true, machineName = "travel-laptop"), BIT_DONE, "studio-pc").title)
        assertNull(notificationWords(row, BIT_DONE, "studio-pc").bigText)
        assertEquals(NotificationWords("ASB", "A session needs attention"), PUBLIC_WORDS)
        for (kind in listOf(BIT_INPUT, BIT_FAILED, BIT_DONE)) for (outcome in listOf("", "limit")) {
            val words = publicWords(row.copy(lastOutcome = outcome), kind).toString()
            for (secret in listOf(question, row.title, "checkout-flow", "studio-pc", "Claude")) assertFalse(secret in words)
        }
        assertEquals(Notification.CATEGORY_REMINDER, notificationCategory(BIT_INPUT))
        assertEquals(Notification.CATEGORY_ERROR, notificationCategory(BIT_FAILED))
        assertEquals(Notification.CATEGORY_STATUS, notificationCategory(BIT_DONE))
        assertEquals("3 alerts: 1 needs input · 1 failed · 1 done",
            summaryText(listOf(notificationTag("a:b", BIT_INPUT), notificationTag("c", BIT_FAILED), notificationTag("d", BIT_DONE))))
        assertEquals("2 alerts: 1 failed", summaryText(listOf("asb-status", notificationTag("c", BIT_FAILED))))
        val board = AsbJson.decodeFromString<Dashboard>(
            """{"threads":[{"id":"cl-1","questionAttention":true,"questionText":"$question"}]}""")
        val saved = AsbJson.encodeToString(update(null, board.threads))
        assertFalse(saved.contains(question) || saved.contains("questionText"))
    }

    @Test fun textOffRepostsDropQuestionTextOnlyWhenNeeded() {
        val question = "Should the retry button keep the old order ID?"
        val asking = Thread(id = "cl-1016", title = "checkout-flow: wire the retry button", projectName = "checkout-flow",
            machineName = "studio-pc", sourceLabel = "Claude", canOpen = true, unread = true, questionAttention = true,
            questionText = question)
        val off = asking.copy(questionText = "")
        val child = ActiveChild(notificationTag(asking.key, BIT_INPUT), notificationId(asking.key, BIT_INPUT), true, 1_700_000_000_000)
        assertEquals(listOf(Repost(child, off)), textOffReposts(listOf(child), listOf(off), ""))
        val muted = asking.copy(muted = true, questionAttention = false, actionRequired = true, actionAttention = true)
        assertEquals(listOf(Repost(child, muted)), textOffReposts(listOf(child), listOf(muted), ""))
        assertNull(childSpec(muted, BIT_INPUT, "studio-pc").words.bigText)
        assertEquals(emptyList<Repost>(), textOffReposts(listOf(child.copy(hasBigText = false)), listOf(off), ""))
        assertEquals(emptyList<Repost>(), textOffReposts(listOf(child), listOf(asking), ""))
        assertEquals(emptyList<Repost>(), textOffReposts(listOf(child), listOf(off.copy(remote = true)), "m-2"))
        val repost = childSpec(off, BIT_INPUT, "studio-pc").copy(whenMs = child.whenMs, onlyAlertOnce = true)
        assertEquals(child.whenMs, repost.publicWhenMs)
    }

    @Test fun channelRoutesQuestionToQuestionsAndApprovalOrBothToApprovals() {
        assertEquals("asb_done", channelFor(BIT_DONE))
        assertEquals("asb_failed", channelFor(BIT_FAILED))
        assertEquals("asb_question", channelFor(BIT_INPUT, InputChange.QUESTION))
        assertEquals("asb_input", channelFor(BIT_INPUT, InputChange.APPROVAL))
        assertEquals("asb_input", channelFor(BIT_INPUT, InputChange.BOTH))
        assertEquals("asb_input", channelFor(BIT_INPUT))

        val questionOnly = Thread(id = "q1", questionAttention = true)
        val approvalOnly = Thread(id = "a1", actionRequired = true)
        val both = Thread(id = "b1", questionAttention = true, actionRequired = true)
        assertEquals("asb_question", childSpec(both, BIT_INPUT, "studio-pc", InputChange.QUESTION).channel)
        assertEquals("asb_input", childSpec(both, BIT_INPUT, "studio-pc", InputChange.APPROVAL).channel)
        assertEquals("asb_input", childSpec(both, BIT_INPUT, "studio-pc", InputChange.BOTH).channel)
        assertEquals("asb_question", childSpec(questionOnly, BIT_INPUT, "studio-pc").channel)
        assertEquals("asb_input", childSpec(approvalOnly, BIT_INPUT, "studio-pc").channel)
        assertEquals("asb_input", childSpec(both, BIT_INPUT, "studio-pc").channel)
    }
}
