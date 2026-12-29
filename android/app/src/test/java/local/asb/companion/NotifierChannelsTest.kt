package local.asb.companion

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.net.Uri
import androidx.test.core.app.ApplicationProvider
import local.asb.companion.data.Thread
import local.asb.companion.notify.ABOUT_APPROVAL
import local.asb.companion.notify.ABOUT_QUESTION
import local.asb.companion.notify.BIT_DONE
import local.asb.companion.notify.BIT_FAILED
import local.asb.companion.notify.BIT_INPUT
import local.asb.companion.notify.Cleared
import local.asb.companion.notify.Event
import local.asb.companion.notify.InputChange
import local.asb.companion.notify.notificationTag
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [36], application = NotificationTokenApp::class)
class NotifierChannelsTest {
    private lateinit var app: NotificationTokenApp
    private lateinit var manager: NotificationManager

    @Before fun setUp() {
        app = ApplicationProvider.getApplicationContext()
        app.preferences.values.clear()
        app.preferences.values["serverName"] = "studio-pc"
        app.preferences.values["deviceId"] = "012345abcdef"
        manager = app.getSystemService(NotificationManager::class.java)
        shadowOf(app).grantPermissions(Manifest.permission.POST_NOTIFICATIONS)
        app.notifier.createChannels()
    }

    @Test fun createChannelsRegistersApprovalsAndQuestionsWithExpectedSounds() {
        val approvals = manager.getNotificationChannel("asb_input")
        assertNotNull(approvals)
        assertEquals("Approvals", approvals.name)
        assertEquals(NotificationManager.IMPORTANCE_HIGH, approvals.importance)
        assertEquals(ABOUT_APPROVAL, approvals.description)
        assertEquals(Uri.parse("android.resource://${app.packageName}/raw/opencode_staplebops_02"), approvals.sound)

        val questions = manager.getNotificationChannel("asb_question")
        assertNotNull(questions)
        assertEquals("Questions", questions.name)
        assertEquals(NotificationManager.IMPORTANCE_HIGH, questions.importance)
        assertEquals(ABOUT_QUESTION, questions.description)
        assertEquals(Uri.parse("android.resource://${app.packageName}/raw/opencode_staplebops_04"), questions.sound)
    }

    @Test fun createChannelsDeletesTheDoneAndFailedChannelsOfAnOlderApp() {
        for (id in listOf("asb_done", "asb_failed")) {
            manager.createNotificationChannel(NotificationChannel(id, id, NotificationManager.IMPORTANCE_DEFAULT))
            assertNotNull(manager.getNotificationChannel(id))
        }
        app.notifier.createChannels()
        assertNull(manager.getNotificationChannel("asb_done"))
        assertNull(manager.getNotificationChannel("asb_failed"))
        assertNotNull(manager.getNotificationChannel("asb_input"))
        assertNotNull(manager.getNotificationChannel("asb_question"))
    }

    @Test fun postRoutesInputChangesAndRespectsChannelImportanceAndSummary() {
        val qRow = Thread(id = "q-1", title = "Question row", questionAttention = true, questionText = "Pick one?")
        val aRow = Thread(id = "a-1", title = "Approval row", actionRequired = true)
        val bRow = Thread(id = "b-1", title = "Both row", questionAttention = true, actionRequired = true, questionText = "Also?")
        val dRow = Thread(id = "d-1", title = "Done row", completionAttention = true)
        val fRow = Thread(id = "f-1", title = "Failed row", failedAttention = true)

        // A Done event and a Failed event are in the same batch and post nothing.
        app.notifier.post(listOf(
            Event(qRow, BIT_INPUT, InputChange.QUESTION),
            Event(aRow, BIT_INPUT, InputChange.APPROVAL),
            Event(bRow, BIT_INPUT, InputChange.BOTH),
            Event(dRow, BIT_DONE),
            Event(fRow, BIT_FAILED),
        ), "")

        val active = manager.activeNotifications.associateBy { it.tag }
        assertEquals("asb_question", active[notificationTag("q-1", BIT_INPUT)]?.notification?.channelId)
        assertEquals("asb_input", active[notificationTag("a-1", BIT_INPUT)]?.notification?.channelId)
        assertEquals("asb_input", active[notificationTag("b-1", BIT_INPUT)]?.notification?.channelId)
        assertEquals(setOf(notificationTag("q-1", BIT_INPUT), notificationTag("a-1", BIT_INPUT), notificationTag("b-1", BIT_INPUT),
            "asb-summary"), active.keys)

        val summary = active["asb-summary"]?.notification
        assertNotNull(summary)
        assertEquals("3 alerts: 3 needs input", summary?.extras?.getCharSequence(Notification.EXTRA_TEXT)?.toString())

        // Dropping question text keeps the notification on asb_question and clears BIG_TEXT.
        app.notifier.dropQuestionText(listOf(qRow.copy(questionText = "")), "")
        val reposted = manager.activeNotifications.first { it.tag == notificationTag("q-1", BIT_INPUT) }.notification
        assertEquals("asb_question", reposted.channelId)
        assertNull(reposted.extras.getCharSequence(Notification.EXTRA_BIG_TEXT))

        // Clearing the row cancels the asb_question notification too.
        app.notifier.cancelCleared(listOf(Cleared("q-1", BIT_INPUT)))
        assertNull(manager.activeNotifications.firstOrNull { it.tag == notificationTag("q-1", BIT_INPUT) })
    }

    @Test fun aDoneOrFailedEventPostsNothing() {
        app.notifier.post(listOf(
            Event(Thread(id = "d-2", title = "Done row", completionAttention = true), BIT_DONE),
            Event(Thread(id = "f-2", title = "Failed row", failedAttention = true, lastOutcome = "limit"), BIT_FAILED),
        ), "")
        assertEquals(0, manager.activeNotifications.size)
    }

    @Test fun disabledQuestionsChannelSkipsQuestionOnlyAndNotifyInputSwitchControlsBoth() {
        val qRow = Thread(id = "q-2", title = "Question row", questionAttention = true)
        val aRow = Thread(id = "a-2", title = "Approval row", actionRequired = true)

        manager.getNotificationChannel("asb_question").importance = NotificationManager.IMPORTANCE_NONE
        app.notifier.post(listOf(
            Event(qRow, BIT_INPUT, InputChange.QUESTION),
            Event(aRow, BIT_INPUT, InputChange.APPROVAL),
        ), "")
        assertNull(manager.activeNotifications.firstOrNull { it.tag == notificationTag("q-2", BIT_INPUT) })
        assertEquals("asb_input", manager.activeNotifications.firstOrNull { it.tag == notificationTag("a-2", BIT_INPUT) }?.notification?.channelId)

        app.notifier.clear()
        manager.getNotificationChannel("asb_question").importance = NotificationManager.IMPORTANCE_HIGH
        app.store.notifyInput = false
        app.notifier.post(listOf(
            Event(qRow, BIT_INPUT, InputChange.QUESTION),
            Event(aRow, BIT_INPUT, InputChange.APPROVAL),
        ), "")
        assertEquals(0, manager.activeNotifications.size)
    }
}
