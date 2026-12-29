package local.asb.companion

import android.Manifest
import android.app.Notification
import android.app.NotificationManager
import android.content.Context
import android.os.Looper
import androidx.test.core.app.ApplicationProvider
import java.util.concurrent.TimeUnit
import kotlinx.serialization.encodeToString
import local.asb.companion.data.AsbJson
import local.asb.companion.data.Dashboard
import local.asb.companion.data.Store
import local.asb.companion.data.Thread
import local.asb.companion.notify.LiveService
import local.asb.companion.notify.LiveUpdate
import local.asb.companion.notify.ScreenPoll
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.SocketPolicy
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.android.controller.ServiceController
import org.robolectric.annotation.Config

class LiveServiceApp : AsbApp() {
    internal val preferences = MemoryPreferences()
    override fun createStore(): Store = Store(preferences)
    override fun onCreate() = Unit
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [36], application = LiveServiceApp::class)
class LiveServiceTest {
    private val app get() = ApplicationProvider.getApplicationContext<LiveServiceApp>()
    private val looper get() = shadowOf(Looper.getMainLooper())
    private lateinit var tls: TlsTestServer
    private var service: ServiceController<LiveService>? = null
    private val board = Dashboard(1, threads = listOf(Thread(id = "one", title = "Made-up task", state = "working")))

    @Before fun start() {
        tls = TlsTestServer.start()
        shadowOf(app).grantPermissions(Manifest.permission.POST_NOTIFICATIONS)
        app.preferences.values.putAll(mapOf("token" to "t".repeat(43), "endpoints" to """[{"kind":"lan","address":"127.0.0.1"}]""",
            "currentEndpoint" to """{"kind":"lan","address":"127.0.0.1"}""", "port" to tls.port, "fingerprint" to tls.fingerprint,
            "deviceId" to "012345abcdef"))
        app.notifier.createChannels()
    }

    @After fun stop() {
        service?.destroy()
        tls.shutdown()
    }

    private fun startService() { service = Robolectric.buildService(LiveService::class.java).create().startCommand(0, 1) }

    private fun await(condition: () -> Boolean) {
        val endMs = System.currentTimeMillis() + 5_000
        while (!condition()) {
            assertTrue("Timed out", System.currentTimeMillis() < endMs)
            looper.idle()
            java.lang.Thread.yield()
        }
    }

    private fun text(): String? = app.getSystemService(NotificationManager::class.java).activeNotifications
        .firstOrNull()?.notification?.extras?.getCharSequence(Notification.EXTRA_TEXT)?.toString()

    @Test fun anOpenOfTheAppEndsTheReadOfTheServiceSoTheScreenDoesNotWait() {
        tls.server.enqueue(MockResponse().setSocketPolicy(SocketPolicy.NO_RESPONSE))
        startService()
        await { tls.server.requestCount == 1 }
        assertTrue(app.notificationMutex.isLocked)
        app.resumed = true
        app.screenPoll.value = ScreenPoll.LIVE
        await { !app.notificationMutex.isLocked }
    }

    @Test fun afterANetworkChangeTheServiceTriesAfterThreeSecondsAndThenHasAllItsPauses() {
        fun reads(count: Int) = await { tls.server.requestCount == count && !app.notificationMutex.isLocked }
        repeat(8) { tls.server.enqueue(MockResponse().setResponseCode(500)) }
        startService()
        reads(1)
        app.networkChanges.value = 1L
        reads(2)
        for ((index, pauseSeconds) in listOf(3L, 30L, 30L, 30L, 60L, 120L).withIndex()) {
            looper.idleFor(pauseSeconds * 1000 - 1, TimeUnit.MILLISECONDS)
            assertFalse("No read before $pauseSeconds s", app.notificationMutex.isLocked)
            assertEquals(index + 2, tls.server.requestCount)
            looper.idleFor(1, TimeUnit.MILLISECONDS)
            reads(index + 3)
        }
    }

    @Test fun theServiceReadsNothingWhileTheResumedAppPollsAlsoWhenThatPollFails() {
        app.resumed = true
        app.screenPoll.value = ScreenPoll.LIVE
        app.liveUpdates.value = LiveUpdate(board.threads, System.currentTimeMillis(), "")
        startService()
        await { text() == "Working: Made-up task" }
        app.screenPoll.value = ScreenPoll.OFFLINE
        looper.idleFor(5, TimeUnit.MINUTES)
        await { text()?.startsWith("Offline") == true }
        assertEquals(0, tls.server.requestCount)
        // The app goes to the background: the service reads again within a second.
        tls.server.enqueue(MockResponse().setBody(AsbJson.encodeToString(board)))
        app.resumed = false
        app.screenPoll.value = ScreenPoll.OFF
        looper.idleFor(1, TimeUnit.SECONDS)
        await { text() == "Working: Made-up task" }
        assertEquals("/phone/v1/dashboard", tls.server.takeRequest(5, TimeUnit.SECONDS)?.path)
    }
}
