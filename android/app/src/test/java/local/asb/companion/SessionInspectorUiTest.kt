package local.asb.companion

import android.app.Application
import android.os.Looper
import android.view.KeyEvent
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.ViewRootForTest
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.click
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.isPopup
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTouchInput
import java.net.InetAddress
import java.util.Collections
import kotlinx.serialization.encodeToString
import local.asb.companion.data.AsbJson
import local.asb.companion.data.Dashboard
import local.asb.companion.data.Endpoint
import local.asb.companion.data.Palette
import local.asb.companion.data.PhoneQuestion
import local.asb.companion.data.QuestionItem
import local.asb.companion.data.QuestionOption
import local.asb.companion.data.Thread
import local.asb.companion.net.AsbApi
import local.asb.companion.net.MemoryPaths
import local.asb.companion.net.sha256Hex
import local.asb.companion.notify.BIT_INPUT
import local.asb.companion.notify.notificationTag
import local.asb.companion.ui.QuestionTap
import local.asb.companion.ui.AsbTheme
import local.asb.companion.ui.ChatScreen
import local.asb.companion.ui.CHAT_EMPTY
import local.asb.companion.ui.SEND_ONLY_NOTE
import local.asb.companion.ui.SessionDashboardPoll
import local.asb.companion.ui.SessionsScreen
import local.asb.companion.ui.SessionsViewModel
import local.asb.companion.ui.muteEndText
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows
import org.robolectric.annotation.Config

@OptIn(ExperimentalTestApi::class)
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [36], application = Application::class, qualifiers = "w393dp-h873dp")
class SessionInspectorUiTest {
    @get:Rule val compose = createComposeRule()
    private lateinit var server: MockWebServer
    private lateinit var api: AsbApi
    private lateinit var model: SessionsViewModel
    private val chat = Thread(id = "local_1", provider = "claude-desktop-code", providerLabel = "Claude", title = "Readable session",
        state = "idle", chat = true, canOpen = true, reference = "asb:1/claude-desktop-code/local_1")
    private val agy = chat.copy(id = "agy:88888888-8888-4888-8888-888888888888", title = "Send-only session",
        chat = false, provider = "antigravity", canMessage = true)
    private val viewOnly = chat.copy(id = "codex:two", provider = "codex", title = "View-only session",
        surface = "cli", chat = null, canOpen = false)
    @Volatile private var row = chat
    @Volatile private var sendText = true
    private var tapsHandled = 0
    private val question = PhoneQuestion("a".repeat(32), listOf(QuestionItem("Test question?", "", listOf(QuestionOption("Yes")))))
    private val actions = Collections.synchronizedList(mutableListOf<Pair<String, String>>())

    @Before fun start() {
        val certificate = HeldCertificate.Builder().commonName("ASB inspector test").ecdsa256().build()
        server = MockWebServer().apply {
            useHttps(HandshakeCertificates.Builder().heldCertificate(certificate).build().sslSocketFactory(), false)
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
                        path.endsWith("/hello") -> """{"api":1,"deviceId":"0123456789ab","sendText":$sendText,"message":true}"""
                        path.endsWith("/chat") -> """{"turns":[],"more":false}"""
                        else -> "{}"
                    })
                }
            }
            start(InetAddress.getByName("127.0.0.1"), 0)
        }
        api = AsbApi(MemoryPaths(listOf(Endpoint("lan", "127.0.0.1"))), server.port, sha256Hex(certificate.certificate.encoded), "t".repeat(43))
        model = SessionsViewModel(api, "Test PC")
    }

    @After fun stop() = server.shutdown()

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

    @Test fun tapOpensChatWithoutAnOpenAction() {
        show()
        card("Open chat").performTouchInput { click() }
        waitForText(CHAT_EMPTY)
        assertTrue(actions.isEmpty())
    }

    @Test fun tapOpensMessageOnlyChatWithoutAnOpenAction() {
        show(agy)
        card("Message").performTouchInput { click() }
        waitForText(SEND_ONLY_NOTE)
        assertTrue(actions.isEmpty())
    }

    @Test fun sendTextOffMakesTapOpenTheInspectorInsteadOfThePc() {
        show(text = false)
        card("Open session menu").performTouchInput { click() }
        compose.onNodeWithText("Open on Test PC").assertExists()
        assertTrue(actions.isEmpty())
    }

    @Test fun changingThePcSwitchUpdatesTheCardWhileTheListStaysOpen() {
        show()
        card("Open chat").assertExists()
        sendText = false
        compose.mainClock.advanceTimeBy(5_100)
        waitFor { model.state.value.sendText == false }
        card("Open session menu").assertExists()
    }

    @Test fun viewOnlyWithoutChatMakesTapOpenTheInspector() {
        show(viewOnly)
        card("Open session menu").performTouchInput { click() }
        compose.onNodeWithText("ASB does not open CLI sessions.").assertExists()
        assertTrue(actions.isEmpty())
    }

    @Test fun holdKeepsOpenCopyAndSwitchesInOrder() {
        show(chat.copy(state = "working"))
        card("Open chat").performTouchInput { longClick() }
        for (name in listOf("Show messages", "Chat", "Message")) compose.onNodeWithText(name).assertDoesNotExist()
        val tops = listOf("Open on Test PC", "Copy reference", "Unread").map {
            compose.onNodeWithText(it).getUnclippedBoundsInRoot().top
        } + mute("Off").getUnclippedBoundsInRoot().top + listOf("Pinned", "In the drawer", "Mark read when done").map {
            compose.onNodeWithText(it).getUnclippedBoundsInRoot().top
        }
        assertTrue(tops.zipWithNext().all { (a, b) -> a < b })
        assertTrue(actions.isEmpty())
    }

    @Test fun timedMuteAndUnmutePostTheOldActionsAndReturnToTheInspector() {
        show()
        card("Open chat").performTouchInput { longClick() }
        mute("Off").performScrollTo().performClick()
        compose.onNodeWithText("Mute").assert(SemanticsMatcher.keyIsDefined(SemanticsProperties.Heading))
        compose.onNodeWithText("Unmute").assertDoesNotExist()
        for (choice in listOf("30 min", "1 hour", "8 hours", "1 day", "Always")) compose.onNodeWithText(choice).assertExists()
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

    private fun systemBack() {
        // Dispatch to the popup window, not to its inner Compose view.
        val root = compose.onNode(isPopup()).fetchSemanticsNode().root as ViewRootForTest
        compose.runOnIdle {
            val popup = root.view.rootView
            assertTrue(popup.dispatchKeyEvent(KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_BACK)))
            assertTrue(popup.dispatchKeyEvent(KeyEvent(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_BACK)))
        }
    }

    @Test fun alwaysMuteShowsItsStateAndBothBackControlsReturnOnePage() {
        show(chat.copy(muted = true))
        card("Open chat").performTouchInput { longClick() }
        mute("Always").performScrollTo().performClick()
        compose.onNodeWithText("Unmute").assertExists()
        compose.onNodeWithContentDescription("Back").performClick()
        mute("Always").performScrollTo().performClick()
        systemBack()
        mute("Always").assertExists()
        systemBack()
        compose.onNodeWithText("Copy reference").assertDoesNotExist()
        assertTrue(actions.isEmpty())
    }

    @Test fun aQuestionChoiceSurvivesTheMutePage() {
        show(chat.copy(state = "waiting", questionPending = true, question = question), text = false)
        card("Open session menu").performTouchInput { longClick() }
        compose.onNodeWithText("Yes").performScrollTo().performClick()
        mute("Off").performScrollTo().performClick()
        compose.onNodeWithContentDescription("Back").performClick()
        compose.onNodeWithText("Yes").assertIsSelected()
        assertTrue(actions.isEmpty())
    }

    @Test fun holdOnAChatRowDoesNotShowItsRequest() {
        show(chat.copy(question = question))
        card("Open chat").performTouchInput { longClick() }
        waitForText("Copy reference")
        compose.onNodeWithText("Test question?").assertDoesNotExist()
    }

    @Test fun holdOnASendOnlyRowDoesNotShowItsRequest() {
        show(agy.copy(question = question))
        card("Message").performTouchInput { longClick() }
        waitForText("Copy reference")
        compose.onNodeWithText("Test question?").assertDoesNotExist()
    }

    @Test fun aNotificationTapBeforeTheDashboardOpensChatWhenOffered() {
        show(chat.copy(question = question), tap = true)
        waitForText("Test question?")
        compose.onNodeWithText("Copy reference").assertDoesNotExist()
        assertEquals(1, tapsHandled)
    }

    @Test fun aNotificationTapOpensTheInspectorWithoutChatOrMessage() {
        show(viewOnly.copy(question = question), tap = true)
        waitForText("Test question?")
        compose.onNodeWithText("Copy reference").assertExists()
        assertEquals(1, tapsHandled)
    }

    @Test fun mainMenuKeepsUsageAndSettingsButNotMessages() {
        show()
        compose.onNodeWithContentDescription("Main menu").performClick()
        compose.onNodeWithText("Messages").assertDoesNotExist()
        compose.onNodeWithText("Usage").assertExists()
        compose.onNodeWithText("Settings").assertExists()
    }
}
