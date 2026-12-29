package local.asb.companion

import android.content.Intent
import android.os.Looper
import androidx.test.core.app.ApplicationProvider
import java.util.concurrent.TimeUnit
import local.asb.companion.data.Store
import local.asb.companion.notify.ACTION_NOTIFICATION
import local.asb.companion.notify.ActionReceiver
import local.asb.companion.notify.BIT_DONE
import local.asb.companion.notify.notificationId
import okhttp3.mockwebserver.MockResponse
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

class NotificationTokenApp : AsbApp() {
    internal val preferences = MemoryPreferences()
    override fun createStore(): Store = Store(preferences)
    override fun onCreate() = Unit
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [36], application = NotificationTokenApp::class)
class NotificationTokenTest {
    @Test fun notificationOpenStillSendsTheTokenAfterMigration() {
        val app = ApplicationProvider.getApplicationContext<NotificationTokenApp>()
        val tls = TlsTestServer.start()
        try {
            val server = tls.server
            server.enqueue(MockResponse().setBody("""{"opened":true}"""))
            server.enqueue(MockResponse().setBody("{}"))
            val token = "t".repeat(43)
            val deviceId = "012345abcdef"
            app.preferences.values.putAll(mapOf("token" to token, "host" to "127.0.0.1", "port" to server.port,
                "fingerprint" to tls.fingerprint, "deviceId" to deviceId))
            app.sendBroadcast(Intent(app, ActionReceiver::class.java).setAction(ACTION_NOTIFICATION)
                .putExtra("id", "one").putExtra("action", "open").putExtra("kind", BIT_DONE)
                .putExtra("notificationId", notificationId("one", BIT_DONE)).putExtra("deviceId", deviceId))
            shadowOf(Looper.getMainLooper()).idle()
            val sent = checkNotNull(server.takeRequest(5, TimeUnit.SECONDS))
            assertEquals("/phone/v1/threads/one/open", sent.path)
            assertEquals("Bearer $token", sent.getHeader("Authorization"))
            assertFalse(app.preferences.contains("token"))
            assertTrue(app.preferences.contains("token_enc"))
            assertEquals("/phone/v1/dashboard", server.takeRequest(5, TimeUnit.SECONDS)?.path)
            shadowOf(Looper.getMainLooper()).idle()
        } finally {
            tls.shutdown()
        }
    }

    @Test fun notificationReadGoesOutWhileAListReadHoldsTheLock() {
        val app = ApplicationProvider.getApplicationContext<NotificationTokenApp>()
        val tls = TlsTestServer.start()
        try {
            val deviceId = "012345abcdef"
            app.preferences.values.putAll(mapOf("token" to "t".repeat(43), "endpoints" to """[{"kind":"lan","address":"127.0.0.1"}]""",
                "currentEndpoint" to """{"kind":"lan","address":"127.0.0.1"}""", "port" to tls.port, "fingerprint" to tls.fingerprint,
                "deviceId" to deviceId))
            app.store.saveBaselineIfPaired("t".repeat(43), """{"one":{"bits":$BIT_DONE}}""", "")
            tls.server.enqueue(MockResponse().setBody("""{"thread":{"id":"one"}}"""))
            assertTrue(app.notificationMutex.tryLock())
            app.sendBroadcast(Intent(app, ActionReceiver::class.java).setAction(ACTION_NOTIFICATION)
                .putExtra("id", "one").putExtra("action", "mark-read").putExtra("kind", BIT_DONE)
                .putExtra("notificationId", notificationId("one", BIT_DONE)).putExtra("deviceId", deviceId))
            shadowOf(Looper.getMainLooper()).idle()
            assertEquals("/phone/v1/threads/one/mark-read", tls.server.takeRequest(5, TimeUnit.SECONDS)?.path)
            fun bits() = app.store.loadBaselineIfPaired("t".repeat(43), "")!!.getValue("one").bits
            // The marks wait for the running read, which still has the old row.
            assertEquals(BIT_DONE, bits())
            app.notificationMutex.unlock()
            val endMs = System.currentTimeMillis() + 5_000
            while (bits() != 0 && System.currentTimeMillis() < endMs) {
                shadowOf(Looper.getMainLooper()).idle()
                java.lang.Thread.yield()
            }
            assertEquals(0, bits())
        } finally {
            tls.shutdown()
        }
    }
}
