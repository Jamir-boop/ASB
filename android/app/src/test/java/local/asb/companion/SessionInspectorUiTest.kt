package local.asb.companion

import android.app.Application
import android.os.Looper
import androidx.compose.runtime.collectAsState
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
import androidx.compose.ui.test.performScrollToIndex
import androidx.compose.ui.test.performSemanticsAction
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.isDisplayed
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.text.TextLayoutResult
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
import local.asb.companion.notify.LiveUpdate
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
import org.junit.Assert.assertNull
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
    @Volatile private var inbox = "{}"
    @Volatile private var sendText = true
    private val hellos = AtomicInteger()
    /** While true, the first list read waits for the inbox read of the shown list, then the PC answers with errors. */
    @Volatile private var failFirstRead = false
    private val hellosBeforeTheList = AtomicInteger()
    private val inboxRead = CountDownLatch(1)
    private var rows = emptyList<Thread>()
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
                            "drawer-in" -> row = row.copy(drawer = true, drawerUntilMs = if (body == "{}") 0L else now + 3_600_000L)
                            "drawer-out" -> row = row.copy(drawer = false, drawerUntilMs = 0L)
                            "mute" -> row = row.copy(muted = true, mutedAtMs = now, mutedUntilMs = now + 1_800_000L)
                            "unmute" -> row = row.copy(muted = false, mutedAtMs = 0L, mutedUntilMs = 0L)
                        }
                        return MockResponse().setBody("{}")
                    }
                    if (failFirstRead) {
                        if (path.endsWith("/hello")) hellosBeforeTheList.incrementAndGet()
                        if (path.endsWith("/connector/inbox")) inboxRead.countDown()
                        if (path.endsWith("/dashboard")) {
                            inboxRead.await(5, TimeUnit.SECONDS)
                            failFirstRead = false
                        }
                        return MockResponse().setResponseCode(500)
                    }
                    return MockResponse().setBody(when {
                        path.endsWith("/connector/inbox") -> inbox
                        path.endsWith("/dashboard") -> AsbJson.encodeToString(Dashboard(1, threads = rows.ifEmpty { listOf(row) }))
                        path.endsWith("/hello") -> {
                            hellos.incrementAndGet()
                            """{"api":1,"deviceId":"0123456789ab","sendText":$sendText}"""
                        }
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
                var inChat by remember { mutableStateOf(false) }
                var selected by remember { mutableStateOf<String?>(null) }
                var pending by remember { mutableStateOf(if (tap) QuestionTap(notificationTag(shown.key, BIT_INPUT), System.currentTimeMillis()) else null) }
                ScreenLayers(if (inChat) Screen.CHAT else Screen.SESSIONS, sessions = { covered ->
                    SessionsScreen(model, "Test PC", cardTextScale = 1f, backgroundCounts = false, covered = covered,
                        onSettings = {}, onUsage = {}, onPairAgain = {}, onChat = { selected = it; inChat = true },
                        questionTap = pending, onQuestionTapDone = { tapsHandled++; pending = null })
                }) {
                    ChatScreen(api, "", selected!!, shown.takeIf { it.id == selected }, listOf(shown), onBack = { inChat = false },
                        requestModel = model)
                }
            }
        }
        waitFor { model.state.value.sendText == text }
    }

    private fun card(label: String) = compose.onNode(hasContentDescription(row.title, substring = true) and SemanticsMatcher.keyIsDefined(SemanticsActions.OnLongClick))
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

    @Test fun inboxShowsShortAgeAndHandlesMissingDate() {
        val context = RuntimeEnvironment.getApplication()
        val account = local.asb.companion.data.InboxAccount(waiting = 2, oldestAtMs = 1000)
        assertEquals("2 · 3h", local.asb.companion.ui.inboxMeta(context, account, 10_801_000))
        assertEquals("2 · 12m", local.asb.companion.ui.inboxMeta(context, account, 721_000))
        assertEquals("2 waiting", local.asb.companion.ui.inboxMeta(context, account.copy(oldestAtMs = null), 1000))
    }

    @Test fun inboxButtonShowsTotalAndSheetTracksWaitingAccounts() {
        inbox = """{"accounts":[{"label":"second","app":"chatgpt","appName":"ChatGPT","title":"Work","waiting":1},
            {"label":"empty","title":"Empty","waiting":0},
            {"label":"demo","app":"claude-duet","appName":"Claude Duet","title":"Demo",
            "waiting":2,"from":["build","docs"]}]}"""
        show()
        val button = compose.onNodeWithContentDescription("3 messages wait for AI accounts")
        waitFor { button.isDisplayed() }
        button.assertHeightIsEqualTo(48.dp).assertWidthIsEqualTo(48.dp)
        compose.onNodeWithText("3").assertExists()
        button.performClick()
        waitForText("Waiting for AI accounts")
        compose.onNodeWithText("Claude Duet · Demo").assertExists()
        compose.onNodeWithText("ChatGPT · Work").assertExists()
        compose.onNodeWithText("Empty").assertDoesNotExist()
        compose.onNodeWithText("from build, docs").assertExists()
        compose.onNodeWithText("Open Claude").assertExists()
        compose.onNodeWithText("Open ChatGPT").assertExists()
        compose.onAllNodesWithText("Copy prompt")[0].performClick()
        compose.onNodeWithText("Copied").assertExists()
        compose.onNodeWithText("Copy prompt").assertExists()
        inbox = """{"accounts":[{"label":"demo","waiting":0},{"label":"second","app":"chatgpt","waiting":100}]}"""
        compose.runOnIdle { model.refresh() }
        waitForText("99+")
        compose.onNodeWithContentDescription("100 messages wait for AI accounts").assertExists()
        compose.onNodeWithText("Open Claude").assertDoesNotExist()
        compose.onNodeWithText("Open ChatGPT").assertExists()
        inbox = """{"accounts":[{"label":"second","waiting":0}]}"""
        compose.runOnIdle { model.refresh() }
        waitFor { compose.onAllNodesWithText("Waiting for AI accounts").fetchSemanticsNodes().isEmpty() }
        compose.onNode(hasContentDescription("messages wait for AI accounts", substring = true)).assertDoesNotExist()
        compose.onNodeWithText("99+").assertDoesNotExist()
    }

    @Test fun questionStateIsHeavierThanWorking() {
        rows = listOf(chat.copy(state = "waiting", questionAttention = true, question = question),
            chat.copy(id = "local_2", title = "Other session", state = "working"))
        show()
        waitFor { compose.onAllNodesWithText("Working", useUnmergedTree = true).fetchSemanticsNodes().isNotEmpty() }
        fun weight(state: String): Int {
            val results = mutableListOf<TextLayoutResult>()
            compose.onNodeWithText(state, useUnmergedTree = true)
                .performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(results) }
            return results.single().layoutInput.style.fontWeight!!.weight
        }
        assertTrue(weight("Waiting") > weight("Working"))
    }

    @Test fun backKeepsFirstRowAndPartialScrollOffset() {
        rows = List(40) { chat.copy(id = "row_$it", title = "Session number $it.") }
        show()
        model.setFilter(model.state.value.filter.copy(query = "number"))
        compose.onNodeWithText("number").assertExists()
        val list = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex))
        list.performScrollToIndex(10).performSemanticsAction(SemanticsActions.ScrollBy) { it(0f, 37f) }
        compose.waitForIdle()
        val first = model.anchorId
        assertTrue(!first.isNullOrEmpty())
        val second = rows[rows.indexOfFirst { it.id == first } + 1]
        val card = compose.onNode(hasContentDescription(second.title, substring = true) and hasClickAction())
        val top = card.fetchSemanticsNode().positionInRoot.y
        card.performClick()
        waitForText(CHAT_EMPTY)
        compose.onNodeWithContentDescription("Back").performClick()
        compose.waitForIdle()
        compose.onNodeWithText("number").assertExists()
        assertEquals(first, model.anchorId)
        assertEquals(top, card.fetchSemanticsNode().positionInRoot.y)
    }

    @Test fun listHelloStopsUnderChatAndResumesOnBack() {
        show()
        card("Open chat").performClick()
        waitForText(CHAT_EMPTY)
        compose.waitForIdle()
        val before = hellos.get()
        compose.mainClock.advanceTimeBy(6_000)
        compose.waitForIdle()
        assertEquals(before, hellos.get())
        compose.onNodeWithContentDescription("Back").performClick()
        waitFor { hellos.get() > before }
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

    @Test fun drawerSwitchOpensTimePageAndPostsTimedAlwaysAndTakeOut() {
        show(chat.copy(unread = true, pending = true))
        card("Open chat").performTouchInput { longClick() }
        fun drawer(state: String) = compose.onNodeWithContentDescription("In the drawer, $state").performScrollTo()
        drawer("Off").performClick()
        compose.onNodeWithText("Put in drawer").assertExists()
        compose.onNodeWithText("30 min").assertDoesNotExist()
        compose.onNodeWithText("1 hour").performClick()
        waitFor { model.state.value.dashboard?.threads?.single()?.drawer == true }
        val end = muteEndText(3_600_000L, row.drawerUntilMs - 3_600_000L)
        drawer("Until $end").performClick()
        waitFor { model.state.value.dashboard?.threads?.single()?.drawer == false }
        drawer("Off").performClick()
        compose.onNodeWithText("Always").performClick()
        waitFor { model.state.value.dashboard?.threads?.single()?.drawer == true }
        drawer("Always").assertExists()
        assertEquals(listOf("/phone/v1/threads/local_1/drawer-in" to "{\"durationMs\":3600000}",
            "/phone/v1/threads/local_1/drawer-out" to "{}", "/phone/v1/threads/local_1/drawer-in" to "{}"), actions.toList())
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

    @Test fun aNotificationTapInAChatOpensTheOtherChatOrTheInspectorAndKeepsTheDraft() {
        val asks = chat.copy(id = "local_2", title = "Second chat.", question = question)
        val noChat = asks.copy(id = "local_3", title = "Third session.", provider = "codex", chat = false)
        rows = listOf(chat.copy(canMessage = true), asks, noChat)
        var tap by mutableStateOf<QuestionTap?>(null)
        var screen by mutableStateOf(Screen.SESSIONS)
        var selected by mutableStateOf("local_1")
        compose.setContent {
            AsbTheme(Palette()) {
                SessionDashboardPoll(model)
                val state = model.state.collectAsState().value
                QuestionTapOverDetail(tap.takeIf { screen == Screen.CHAT }, state, onDone = { tap = null },
                    onList = { screen = Screen.SESSIONS }, onChat = { id, _ -> selected = id; screen = Screen.CHAT })
                ScreenLayers(screen, sessions = { covered ->
                    SessionsScreen(model, "Test PC", cardTextScale = 1f, backgroundCounts = false, covered = covered,
                        onSettings = {}, onUsage = {}, onPairAgain = {}, onChat = { selected = it; screen = Screen.CHAT },
                        questionTap = tap.takeIf { screen == Screen.SESSIONS }, onQuestionTapDone = { tap = null })
                }) {
                    ChatLayers("", selected) { engine, id ->
                        ChatScreen(api, engine, id, state.dashboard?.threads?.firstOrNull { it.id == id }, rows, onBack = {},
                            requestModel = model)
                    }
                }
            }
        }
        waitFor { model.state.value.sendText == true }
        screen = Screen.CHAT
        waitFor { compose.onAllNodes(hasContentDescription("Message") and hasSetTextAction()).fetchSemanticsNodes().isNotEmpty() }
        compose.onNode(hasContentDescription("Message") and hasSetTextAction()).performTextInput("Half a message")
        tap = QuestionTap(notificationTag(asks.key, BIT_INPUT), System.currentTimeMillis())
        waitForText("Test question?")
        assertEquals("local_2", selected)
        assertNull(tap)
        assertEquals("Half a message", model.chats.draft("", "local_1").composer.draft)
        tap = QuestionTap(notificationTag(noChat.key, BIT_INPUT), System.currentTimeMillis())
        waitForText("Copy reference")
        assertEquals(Screen.SESSIONS, screen)
    }

    @Test fun aNotificationTapBeforeTheDashboardOpensChatWhenOffered() {
        show(chat.copy(question = question), tap = true)
        waitForText("Test question?")
        compose.onNodeWithText("Copy reference").assertDoesNotExist()
        assertEquals(1, tapsHandled)
    }

    @Test fun aNotificationTapOnTheListOfTheProcessWaitsForTheTextSwitchAfterAFailedFirstRead() {
        val asked = chat.copy(question = question)
        model = SessionsViewModel(api, "Test PC", lastRows = LiveUpdate(listOf(asked), System.currentTimeMillis() - 30_000, ""))
        failFirstRead = true
        show(asked, tap = true)
        waitForText("Test question?")
        compose.onNodeWithText("Copy reference").assertDoesNotExist()
        assertEquals(1, tapsHandled)
        assertEquals(0, hellosBeforeTheList.get())
    }
}
