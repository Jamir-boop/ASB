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
import local.asb.companion.notify.Event
import local.asb.companion.notify.InputChange
import local.asb.companion.notify.NotificationRow
import local.asb.companion.notify.NotificationWords
import local.asb.companion.notify.PUBLIC_INPUT_WORDS
import local.asb.companion.notify.PUBLIC_WORDS
import local.asb.companion.notify.Repost
import local.asb.companion.notify.actionExtras
import local.asb.companion.notify.actionOpened
import local.asb.companion.notify.channelFor
import local.asb.companion.notify.childSpec
import local.asb.companion.notify.diff
import local.asb.companion.notify.mergeActionBaseline
import local.asb.companion.notify.notificationId
import local.asb.companion.notify.notificationRow
import local.asb.companion.notify.notificationTag
import local.asb.companion.notify.notificationWords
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

    @Test fun actionReadKeepsOtherRowsAndAllowsTheNextQuestion() {
        val old = mapOf("read" to Mark(BIT_INPUT), "other" to Mark(BIT_FAILED))
        val baseline = mergeActionBaseline(old, Thread(id = "read"))!!
        assertEquals(mapOf("read" to Mark(0), "other" to Mark(BIT_FAILED)), baseline)
        val asks = Thread(id = "read", questionAttention = true)
        assertEquals(listOf(Event(asks)), diff(baseline, listOf(asks)))
        assertNull(mergeActionBaseline(null, asks))
    }

    @Test fun actionMergeNeverAddsABit() {
        val old = mapOf("row" to Mark(BIT_DONE))
        val grown = Thread(id = "row", completionAttention = true, failedAttention = true, questionAttention = true)
        val merged = mergeActionBaseline(old, grown)!!
        assertEquals(BIT_DONE, merged["row"]?.bits)
        assertEquals(listOf(Event(grown)), diff(merged, listOf(grown)))
        assertEquals(0, mergeActionBaseline(emptyMap(), grown)!!["row"]?.bits)
    }

    @Test fun manualCheckPostsWhileTheAppIsResumed() {
        assertTrue(shouldPost(manual = true, resumed = true))
        assertTrue(shouldPost(manual = false, resumed = false))
        assertFalse(shouldPost(manual = false, resumed = true))
    }

    @Test fun stableIdsKeepHashCollisionsSeparateByTag() {
        assertEquals(notificationId("Aa"), notificationId("BB"))
        assertFalse(notificationTag("Aa") == notificationTag("BB"))
    }

    @Test fun actionExtrasNameTheRowOnItsEngineAndTheKeyOnEveryEngine() {
        val row = Thread(id = "m:bbbbbbbbbbbbbbbb:codex:1", globalId = "aaaaaaaaaaaaaaaa:codex:1")
        assertEquals(mapOf("id" to row.id, "key" to row.key, "engine" to "bbbbbbbbbbbbbbbb", "action" to "mark-read",
            "notificationId" to notificationId("aaaaaaaaaaaaaaaa:codex:1"), "deviceId" to "012345abcdef"),
            actionExtras(row, "mark-read", "bbbbbbbbbbbbbbbb", "012345abcdef"))
        assertEquals(NotificationRow(row.id, row.key, "bbbbbbbbbbbbbbbb"), notificationRow(row.id, row.key, "bbbbbbbbbbbbbbbb"))
        assertEquals(NotificationRow("codex:1", "codex:1", ""), notificationRow("codex:1", null, null))
        assertNull(notificationRow("", "key", ""))
    }

    @Test fun actionMergeKeepsTheOldRequestIds() {
        val old = mapOf("row" to Mark(BIT_DONE or BIT_FAILED or BIT_INPUT, "approval", "question"))
        assertEquals(mapOf("row" to Mark(0, "approval", "question")), mergeActionBaseline(old, Thread(id = "row")))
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
            notificationWords(row, "studio-pc"))
        assertEquals("Waiting for approval · studio-pc", notificationWords(row.copy(actionRequired = true), "studio-pc").title)
        assertEquals("Needs your answer · travel-laptop",
            notificationWords(row.copy(remote = true, machineName = "travel-laptop"), "studio-pc").title)
        assertEquals(NotificationWords("ASB", "A session needs attention"), PUBLIC_WORDS)
        val spec = childSpec(row, "studio-pc")
        assertEquals(PUBLIC_INPUT_WORDS, spec.public)
        for (secret in listOf(question, row.title, "checkout-flow", "studio-pc", "Claude")) assertFalse(secret in spec.public.toString())
        assertEquals(Notification.CATEGORY_REMINDER, spec.category)
        assertEquals("3 alerts: 3 needs input",
            summaryText(listOf(notificationTag("a:b"), notificationTag("c"), notificationTag("d"))))
        assertEquals("2 alerts: 1 needs input", summaryText(listOf("asb-status", notificationTag("c"))))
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
        val child = ActiveChild(notificationTag(asking.key), notificationId(asking.key), true, 1_700_000_000_000)
        assertEquals(listOf(Repost(child, off)), textOffReposts(listOf(child), listOf(off), ""))
        val muted = asking.copy(muted = true, questionAttention = false, actionRequired = true, actionAttention = true)
        assertEquals(listOf(Repost(child, muted)), textOffReposts(listOf(child), listOf(muted), ""))
        assertNull(childSpec(muted, "studio-pc").words.bigText)
        assertEquals(emptyList<Repost>(), textOffReposts(listOf(child.copy(hasBigText = false)), listOf(off), ""))
        assertEquals(emptyList<Repost>(), textOffReposts(listOf(child), listOf(asking), ""))
        assertEquals(emptyList<Repost>(), textOffReposts(listOf(child), listOf(off.copy(remote = true)), "m-2"))
        val repost = childSpec(off, "studio-pc").copy(whenMs = child.whenMs, onlyAlertOnce = true)
        assertEquals(child.whenMs, repost.publicWhenMs)
    }

    @Test fun channelRoutesQuestionToQuestionsAndApprovalOrBothToApprovals() {
        assertEquals("asb_question", channelFor(InputChange.QUESTION))
        assertEquals("asb_input", channelFor(InputChange.APPROVAL))
        assertEquals("asb_input", channelFor(InputChange.BOTH))
        assertEquals("asb_input", channelFor())

        val questionOnly = Thread(id = "q1", questionAttention = true)
        val approvalOnly = Thread(id = "a1", actionRequired = true)
        val both = Thread(id = "b1", questionAttention = true, actionRequired = true)
        assertEquals("asb_question", childSpec(both, "studio-pc", InputChange.QUESTION).channel)
        assertEquals("asb_input", childSpec(both, "studio-pc", InputChange.APPROVAL).channel)
        assertEquals("asb_input", childSpec(both, "studio-pc", InputChange.BOTH).channel)
        assertEquals("asb_question", childSpec(questionOnly, "studio-pc").channel)
        assertEquals("asb_input", childSpec(approvalOnly, "studio-pc").channel)
        assertEquals("asb_input", childSpec(both, "studio-pc").channel)
    }
}
