package local.asb.companion

import android.app.Application
import android.os.Looper
import android.provider.Settings
import androidx.compose.runtime.snapshots.Snapshot
import androidx.compose.ui.MotionDurationScale
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.graphics.toPixelMap
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.semantics.getOrNull
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.math.abs
import local.asb.companion.data.Palette
import local.asb.companion.net.AsbApi
import local.asb.companion.ui.AsbTheme
import local.asb.companion.ui.UsageScreen
import local.asb.companion.ui.activityColorsOf
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.RecordedRequest
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [36], application = Application::class, qualifiers = "w393dp-h2400dp-mdpi")
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@OptIn(ExperimentalTestApi::class)
class UsageScreenUiTest {
    private val resolver get() = RuntimeEnvironment.getApplication().contentResolver
    private val scale = object : MotionDurationScale {
        override val scaleFactor get() = Settings.Global.getFloat(resolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f)
    }
    @get:Rule val compose = createComposeRule(effectContext = scale)

    private lateinit var tls: TlsTestServer
    private val week = CountDownLatch(1)
    @Volatile private var failing = false

    // Codex and Maker A have 75 % of the cost and 25 % of the tokens, so the order of the providers and the bars change with the metric.
    private fun report(period: String, machine: String) = """{"period":"$period","nowMs":1790000000000,
        "buckets":{"unit":"day","startsMs":[1789900000000]},
        "machines":[{"machineId":"m1","name":"$machine","state":"local"}],
        "records":[{"machineId":"m1","app":"codex","model":"model-a","maker":"Maker A","tokens":{"output":100},"cost":{"output":3,"total":3}},
            {"machineId":"m1","app":"claude","model":"model-b","maker":"Maker B","tokens":{"output":300},"cost":{"output":1,"total":1}}],
        "prices":{"status":"fresh","fetchedAtMs":1789900000000}}"""

    @Before fun start() {
        AsbApi.forgetUsage()
        tls = TlsTestServer.start("ASB usage test") {
            dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse {
                    val period = request.requestUrl!!.queryParameter("period")
                    if (period == "7d" && !failing) assertTrue(week.await(20, TimeUnit.SECONDS))
                    return if (failing || period == "90d") MockResponse().setResponseCode(500).setBody("""{"error":"Made-up failure."}""")
                        else MockResponse().setBody(report(period!!, if (period == "7d") "Beta" else "Alpha"))
                }
            }
        }
    }

    @After fun stop() {
        week.countDown()
        tls.shutdown()
        AsbApi.forgetUsage()
    }

    private fun show() {
        val api = tls.api()
        compose.setContent { AsbTheme(Palette()) { UsageScreen(api, "", onBack = {}) } }
    }
    private fun count(matcher: SemanticsMatcher) = compose.onAllNodes(matcher).fetchSemanticsNodes().size
    private fun waitFor(condition: () -> Boolean) = compose.waitUntil(20_000) {
        shadowOf(Looper.getMainLooper()).idle()
        condition()
    }

    // A row of the page reads as its name, its value, and its share.
    private fun row(name: String) = SemanticsMatcher("the row of $name") { node ->
        node.config.getOrNull(SemanticsProperties.Text).orEmpty().map { it.text }.let { it.firstOrNull() == name && it.size == 3 }
    }
    private val rows = row("Codex")
    private val loading = SemanticsMatcher("the loading page") { node ->
        node.config.getOrNull(SemanticsProperties.ContentDescription).orEmpty().contains("Loading usage, 7 days")
    }

    @Test fun theOldPageStaysWhileAPeriodLoadsAndAnErrorReplacesIt() {
        show()
        waitFor { count(rows) == 1 }
        compose.onNodeWithContentDescription("7 days").performClick()
        // The period has no report yet: the old page stays, and TalkBack gets one loading line and no old row.
        waitFor { count(loading) == 1 }
        assertEquals(0, count(rows))
        val old = compose.onRoot().captureToImage().toPixelMap()
        val background = activityColorsOf(Palette()).background
        val dimmed = activityColorsOf(Palette()).apps.getValue("codex").let { app ->
            (0 until old.height).any { y -> (0 until old.width).any { x ->
                abs(old[x, y].red - (app.red + background.red) / 2) < .01f && abs(old[x, y].blue - (app.blue + background.blue) / 2) < .01f
            } }
        }
        assertTrue(dimmed)
        week.countDown()
        waitFor { count(rows) == 1 && count(loading) == 0 }
        assertEquals(1, count(SemanticsMatcher("the machine of the new period") { node ->
            node.config.getOrNull(SemanticsProperties.ContentDescription).orEmpty().any { it.startsWith("Beta, ") && "Codex" in it }
        }))
        // The error of a period with no report replaces the old page.
        compose.onNodeWithContentDescription("90 days").performClick()
        waitFor { count(hasText("Cannot load usage")) == 1 }
        assertEquals(0, count(rows))
        // A period in memory shows at once, also when its next read fails.
        failing = true
        compose.onNodeWithContentDescription("7 days").performClick()
        compose.waitForIdle()
        assertEquals(1, count(rows))
        waitFor { count(hasText("Made-up failure.")) == 1 }
        assertEquals(1, count(rows))
    }
    @Test fun rowBarsTakeTheirShareAtOnceWithAnimationsOff() {
        Settings.Global.putFloat(resolver, Settings.Global.ANIMATOR_DURATION_SCALE, 0f)
        show()
        waitFor { count(rows) == 1 }
        compose.mainClock.autoAdvance = false
        fun frame(ms: Long) {
            compose.runOnIdle { Snapshot.sendApplyNotifications() }
            compose.mainClock.advanceTimeBy(ms, ignoreFrameDuration = true)
            compose.waitForIdle()
        }
        fun bar() = compose.onNode(row("Maker A")).captureToImage().asAndroidBitmap()
        val cost = bar()
        compose.onNode(hasText("Tokens") and hasClickAction()).performClick()
        frame(16)
        val tokens = bar()
        assertFalse(cost.sameAs(tokens))
        frame(300)
        assertTrue(tokens.sameAs(bar()))
    }
}
