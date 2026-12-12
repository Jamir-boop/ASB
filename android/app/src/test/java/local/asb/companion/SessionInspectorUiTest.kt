package local.asb.companion

import android.app.Application
import android.os.Looper
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertHeightIsEqualTo
import androidx.compose.ui.test.assertWidthIsEqualTo
import androidx.compose.ui.test.click
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.unit.dp
import java.util.Collections
import kotlinx.serialization.encodeToString
import local.asb.companion.data.AsbJson
import local.asb.companion.data.Dashboard
import local.asb.companion.data.Palette
import local.asb.companion.data.PhoneQuestion
import local.asb.companion.data.QuestionItem
import local.asb.companion.data.QuestionOption
import local.asb.companion.data.Store
import local.asb.companion.data.Thread
import local.asb.companion.net.AsbApi
import local.asb.companion.notify.BIT_INPUT
import local.asb.companion.notify.notificationTag
import local.asb.companion.ui.AsbTheme
import local.asb.companion.ui.CHAT_EMPTY
import local.asb.companion.ui.ChatScreen
import local.asb.companion.ui.QuestionTap
import local.asb.companion.ui.SessionDashboardPoll
import local.asb.companion.ui.SessionsScreen
import local.asb.companion.ui.SessionsViewModel
import local.asb.companion.ui.muteEndText
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.RecordedRequest
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows
import org.robolectric.annotation.Config

@OptIn(ExperimentalTestApi::class)
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [36], application = Application::class, qualifiers = "w393dp-h873dp")
class SessionInspectorUiTest {
    @get:Rule val compose = createComposeRule()
    private lateinit var tls: TlsTestServer
    private lateinit var api: AsbApi
    private lateinit var model: SessionsViewModel
    private val chat = Thread(id = "local_1", provider = "claude-desktop-code", providerLabel = "Claude", title = "Readable session",
        state = "idle", chat = true, canOpen = true, reference = "asb:1/claude-desktop-code/local_1")
    @Volatile private var row = chat
    @Volatile private var sendText = true
    private var tapsHandled = 0
    private val question = PhoneQuestion("a".repeat(32), listOf(QuestionItem("Test question?", "", listOf(QuestionOption("Yes")))))
    private val actions = Collections.synchronizedList(mutableListOf<Pair<String, String>>())

    @Before fun start() {
        tls = TlsTestServer.start("ASB inspector test") {
            dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse {
                    val path = request.requestUrl!!.encodedPath
                    if (request.method == "POST") {
                        val body = request.body.readUtf8()
                        actions += path to body
                        val now = System.currentTimeMillis()
                        when (path.substringAfterLast('/')) {
                            "mute" -> row = row.copy(muted = true, mutedAtMs = now, mutedUntilMs = now + 1_800_000L)
                            "unmute" -> row = row.copy(muted = false, mutedAtMs = 0L, mutedUntilMs = 0L)
                        }
                        return MockResponse().setBody("{}")
                    }
                    return MockResponse().setBody(when {
                        path.endsWith("/dashboard") -> AsbJson.encodeToString(Dashboard(1, threads = listOf(row)))
                        path.endsWith("/hello") -> """{"api":1,"deviceId":"0123456789ab","sendText":$sendText}"""
                        path.endsWith("/chat") -> """{"turns":[],"more":false}"""
                        else -> "{}"
                    })
                }
            }
        }
        api = tls.api()
        model = SessionsViewModel(api, "Test PC")
    }

    @After fun stop() = tls.shutdown()

    private fun show(shown: Thread = chat, text: Boolean = true, tap: Boolean = false) {
        row = shown
        sendText = text
        compose.setContent {
            AsbTheme(Palette()) {
                SessionDashboardPoll(model)
                var selected by remember { mutableStateOf<String?>(null) }
                var pending by remember { mutableStateOf(if (tap) QuestionTap(notificationTag(shown.key, BIT_INPUT), System.currentTimeMillis()) else null) }
                val id = selected
                if (id == null) SessionsScreen(model, "Test PC", cardTextScale = 1f, backgroundCounts = false,
                    onSettings = {}, onUsage = {}, onPairAgain = {}, onChat = { selected = it },
                    questionTap = pending, onQuestionTapDone = { tapsHandled++; pending = null })
                else ChatScreen(api, "", id, shown.takeIf { it.id == id }, listOf(shown), onBack = { selected = null },
                    requestModel = model)
            }
        }
        waitFor { model.state.value.sendText == text }
    }

    private fun card(label: String) = compose.onNode(hasContentDescription(row.title, substring = true) and hasClickAction())
        .assert(SemanticsMatcher("click label is $label") { it.config[SemanticsActions.OnClick].label == label })

    private fun mute(state: String) = compose.onNodeWithContentDescription("Mute, $state")
        .assert(SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.Button))

    private fun waitFor(condition: () -> Boolean) = compose.waitUntil(20_000) {
        Shadows.shadowOf(Looper.getMainLooper()).idle()
        condition()
    }

    private fun waitForText(text: String) = waitFor {
        compose.onAllNodesWithText(text).fetchSemanticsNodes().isNotEmpty()
    }

    @Test fun doubleZoomDoublesWorkingDotAndCornerCircle() {
        Store(RuntimeEnvironment.getApplication()).cardZoom = 200
        show(chat.copy(state = "working", pinned = true))
        compose.onNodeWithTag("working-dot", useUnmergedTree = true).assertWidthIsEqualTo(12.dp).assertHeightIsEqualTo(12.dp)
        compose.onNodeWithTag("corner-circle", useUnmergedTree = true).assertWidthIsEqualTo(48.dp).assertHeightIsEqualTo(48.dp)
    }

    @Test fun tapOpensChatWithoutAnOpenAction() {
        show()
        card("Open chat").performTouchInput { click() }
        waitForText(CHAT_EMPTY)
        assertTrue(actions.isEmpty())
    }

    @Test fun sendTextOffMakesTapOpenTheInspectorInsteadOfThePc() {
        show(text = false)
        card("Open session menu").performTouchInput { click() }
        compose.onNodeWithText("Open on Test PC").assertExists()
        assertTrue(actions.isEmpty())
    }

    @Test fun timedMuteAndUnmutePostTheOldActionsAndReturnToTheInspector() {
        show()
        card("Open chat").performTouchInput { longClick() }
        mute("Off").performScrollTo().performClick()
        compose.onNodeWithText("30 min").performClick()
        compose.onNodeWithText("Copy reference").assertExists()
        waitFor { model.state.value.dashboard?.threads?.single()?.muted == true }
        val end = muteEndText(1_800_000L, row.mutedAtMs)
        mute("Until $end").performScrollTo().performClick()
        compose.onNodeWithText("Unmute").performClick()
        waitFor { model.state.value.dashboard?.threads?.single()?.muted == false }
        mute("Off").assertExists()
        assertEquals(listOf("/phone/v1/threads/local_1/mute" to "{\"durationMs\":1800000}",
            "/phone/v1/threads/local_1/unmute" to "{}"), actions.toList())
    }

    @Test fun aNotificationTapBeforeTheDashboardOpensChatWhenOffered() {
        show(chat.copy(question = question), tap = true)
        waitForText("Test question?")
        compose.onNodeWithText("Copy reference").assertDoesNotExist()
        assertEquals(1, tapsHandled)
    }
}
