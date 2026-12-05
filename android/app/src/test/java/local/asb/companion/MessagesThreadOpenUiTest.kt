package local.asb.companion

import android.app.Application
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.height
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.SemanticsNodeInteraction
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.dp
import kotlinx.serialization.encodeToString
import local.asb.companion.data.ActivityMachine
import local.asb.companion.data.ActivityMessage
import local.asb.companion.data.ActivityMessages
import local.asb.companion.data.ActivityThread
import local.asb.companion.data.AsbJson
import local.asb.companion.data.Endpoint
import local.asb.companion.data.Seat
import local.asb.companion.data.THREAD_FEWER
import local.asb.companion.net.AsbApi
import local.asb.companion.net.MemoryPaths
import local.asb.companion.net.sha256Hex
import local.asb.companion.ui.MessagesScreen
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import java.net.InetAddress

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [36], application = Application::class, qualifiers = "w400dp-h700dp-mdpi")
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class MessagesThreadOpenUiTest {
    @get:Rule val compose = createComposeRule()
    private val server = MockWebServer()
    private val fontScale = mutableFloatStateOf(1f)
    private val viewport get() = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsProperties.VerticalScrollAxisRange))
    private val newest get() = compose.onNodeWithText("Newest fixture", substring = true)
    private val head get() = compose.onNodeWithText("Outgoing")

    @After fun stop() = server.shutdown()

    private fun open(count: Int, lines: Int, height: Int = 440, askForFewer: Boolean = false) {
        val messages = List(count) { index ->
            ActivityMessage("message-$index", "sender", "receiver", atMs = 10_000L + index, status = "accepted",
                text = if (index == count - 1) List(lines) { "Newest fixture ${it + 1}" }.joinToString("\n") else "Older fixture $index")
        }
        val report = ActivityMessages(period = "24h", nowMs = 20_000,
            machines = listOf(ActivityMachine("pc", "Test PC", self = true, state = "online")),
            seats = listOf(Seat("sender", "Sender", "codex", "pc"), Seat("receiver", "Receiver", "codex", "pc")),
            messages = messages.map { it.copy(text = null) })
        val certificate = HeldCertificate.Builder().commonName("Messages UI test").ecdsa256().build()
        server.useHttps(HandshakeCertificates.Builder().heldCertificate(certificate).build().sslSocketFactory(), false)
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse = when (request.requestUrl?.encodedPath) {
                "/phone/v1/hello" -> MockResponse().setBody("""{"api":1,"deviceId":"0123456789ab","sendText":true}""")
                "/phone/v1/activity/messages" -> MockResponse().setBody(AsbJson.encodeToString(report))
                "/phone/v1/activity/thread" -> if (askForFewer && request.requestUrl?.queryParameter("limit") != THREAD_FEWER.toString()) {
                    MockResponse().setResponseCode(502).setBody("""{"error":"The ASB reply is too large."}""")
                } else MockResponse().setBody(AsbJson.encodeToString(ActivityThread(count, messages)))
                else -> MockResponse().setResponseCode(404)
            }
        }
        server.start(InetAddress.getByName("127.0.0.1"), 0)
        val api = AsbApi(MemoryPaths(listOf(Endpoint("lan", "127.0.0.1"))), server.port,
            sha256Hex(certificate.certificate.encoded), "t".repeat(43))
        val selected = mutableStateOf<String?>(null)
        compose.setContent {
            CompositionLocalProvider(LocalDensity provides Density(LocalDensity.current.density, fontScale.floatValue)) {
                Box(Modifier.height(height.dp)) {
                    MessagesScreen(api, "", selected.value, onSelect = { selected.value = it }, onBack = {})
                }
            }
        }
        compose.waitUntil(5_000) { compose.onAllNodesWithText("Recent").fetchSemanticsNodes().isNotEmpty() }
        compose.mainClock.autoAdvance = false
        compose.runOnIdle { selected.value = "sender" }
        awaitText(if (askForFewer) "Show fewer messages" else "Newest fixture")
    }

    private fun awaitText(text: String) {
        compose.waitUntil(5_000) {
            compose.mainClock.advanceTimeByFrame()
            compose.onAllNodesWithText(text, substring = true).fetchSemanticsNodes().isNotEmpty()
        }
    }

    private fun settle() {
        compose.mainClock.advanceTimeBy(1_200)
        compose.waitForIdle()
    }

    private fun SemanticsNodeInteraction.span(): Pair<Float, Float> = fetchSemanticsNode().let {
        it.positionInRoot.y to it.positionInRoot.y + it.size.height
    }

    private fun scrollPx(): Float = viewport.fetchSemanticsNode().config[SemanticsProperties.VerticalScrollAxisRange].value()

    private fun assertNewestFits() {
        val (top, bottom) = newest.span()
        val (viewTop, viewBottom) = viewport.span()
        val (_, headBottom) = head.span()
        assertTrue("newest $top..$bottom; head ends at $headBottom; viewport $viewTop..$viewBottom",
            top >= maxOf(viewTop, headBottom) - 1 && bottom <= viewBottom + 1)
    }

    @Test fun longThreadShowsNewestAboveLedger() {
        open(count = 24, lines = 5)
        settle()
        assertNewestFits()
        assertTrue(compose.onNodeWithText("Recent").span().first > viewport.span().second)
    }

    @Test fun shortThreadShowsNewestWithHead() {
        open(count = 1, lines = 1)
        settle()
        assertNewestFits()
        assertTrue(head.span().first >= viewport.span().first)
    }

    @Test fun tallerThanViewportStartsBelowStickyHead() {
        open(count = 24, lines = 6, height = 172)
        settle()
        val (top, bottom) = newest.span()
        val expectedTop = head.span().second + with(compose.density) { 10.dp.toPx() }
        val (viewTop, viewBottom) = viewport.span()
        assertTrue("fixture height ${bottom - top}; viewport height ${viewBottom - viewTop}", bottom - top > viewBottom - viewTop)
        assertTrue("the start must be visible", top < viewBottom)
        assertEquals("newest starts below the sticky head", expectedTop, top, 1f)
    }

    @Test fun waitsForLateTextGrowthWithoutAnEarlyScroll() {
        open(count = 24, lines = 9)
        val before = scrollPx()
        compose.mainClock.advanceTimeBy(500)
        val during = scrollPx()
        val (top, bottom) = newest.span()
        compose.runOnIdle { fontScale.floatValue = 1.45f }
        compose.mainClock.advanceTimeBy(150)
        val (grownTop, grownBottom) = newest.span()
        assertTrue("fixture must grow after open", grownBottom - grownTop > bottom - top)
        settle()
        assertNewestFits()
        assertTrue(compose.onNodeWithText("Show more").span().second <= viewport.span().second + 1)
        assertEquals("no early scroll", before, during, 0f)
    }

    @Test fun opensAtNewestAfterRequestingFewerMessages() {
        open(count = 24, lines = 5, askForFewer = true)
        settle()
        compose.onNodeWithText("Show fewer messages").performClick()
        awaitText("Newest fixture")
        settle()
        assertNewestFits()
    }

    @Test fun aSwipeDuringSettlingKeepsTheUsersPlace() {
        open(count = 24, lines = 5)
        val before = scrollPx()
        viewport.performTouchInput {
            down(Offset(center.x, height * .8f))
            moveTo(Offset(center.x, height * .4f), delayMillis = 100)
            advanceEventTime(120)
            up()
        }
        compose.mainClock.advanceTimeBy(200)
        val after = scrollPx()
        assertTrue("the swipe must scroll the page: $before -> $after", after > before)
        settle()
        assertEquals("opening must not scroll after the swipe", after, scrollPx(), 0f)
    }
}
