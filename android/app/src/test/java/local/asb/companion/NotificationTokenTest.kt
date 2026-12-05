package local.asb.companion

import android.content.Intent
import android.os.Looper
import androidx.test.core.app.ApplicationProvider
import java.net.InetAddress
import java.util.concurrent.TimeUnit
import local.asb.companion.data.Store
import local.asb.companion.net.sha256Hex
import local.asb.companion.notify.ACTION_NOTIFICATION
import local.asb.companion.notify.ActionReceiver
import local.asb.companion.notify.BIT_DONE
import local.asb.companion.notify.notificationId
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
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
        val certificate = HeldCertificate.Builder().commonName("ASB test").ecdsa256().build()
        val tls = HandshakeCertificates.Builder().heldCertificate(certificate).build()
        MockWebServer().use { server ->
            server.useHttps(tls.sslSocketFactory(), false)
            server.start(InetAddress.getByName("127.0.0.1"), 0)
            server.enqueue(MockResponse().setBody("""{"opened":true}"""))
            server.enqueue(MockResponse().setBody("{}"))
            val token = "t".repeat(43)
            val deviceId = "012345abcdef"
            app.preferences.values.putAll(mapOf("token" to token, "host" to "127.0.0.1", "port" to server.port,
                "fingerprint" to sha256Hex(certificate.certificate.encoded), "deviceId" to deviceId))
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
        }
    }
}
