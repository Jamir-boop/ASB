package local.asb.companion

import android.app.Application
import android.os.Looper
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.unit.dp
import java.util.Collections
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import local.asb.companion.data.*
import local.asb.companion.net.AsbApi
import local.asb.companion.net.ROUTE_NOT_AVAILABLE
import local.asb.companion.ui.*
import okhttp3.mockwebserver.*
import org.junit.*
import org.junit.Assert.*
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [36], application = Application::class, qualifiers = "w393dp-h873dp")
class ChatRequestUiTest {
    @OptIn(ExperimentalTestApi::class)
    @get:Rule val compose = createComposeRule(effectContext = StandardTestDispatcher())

    private lateinit var tls: TlsTestServer
    private lateinit var api: AsbApi
    private lateinit var model: SessionsViewModel
    private val posts = Collections.synchronizedList(mutableListOf<Pair<String, String>>())
    private val chats = AtomicInteger()
    private val viewportHeight = mutableStateOf(873.dp)
    private val question = PhoneQuestion("a".repeat(32), listOf(QuestionItem("Proceed?", "", listOf(QuestionOption("Yes")),
        multiSelect = true, allowOther = true)))
    private val approval = PhoneApproval("b".repeat(32), "tool", "Allow Bash?",
        listOf(ApprovalItem("Command", "echo made-up", mono = true)), note = true)
    private val row = Thread(id = "local_1", title = "Made-up chat", provider = "claude-desktop-code")
    @Volatile private var dashboardRow = row
    @Volatile private var answerError: Pair<Int, String>? = null
    @Volatile private var clearOnAnswer = false
    @Volatile private var transcript = """{"turns":[{"role":"assistant","text":"Last turn","atMs":1,"cut":false}],"more":false}"""

    @Before fun start() {
        tls = TlsTestServer.start("ASB chat request test") {
            dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse {
                    val path = request.requestUrl!!.encodedPath
                    return when {
                        path.endsWith("/dashboard") -> MockResponse().setBody(AsbJson.encodeToString(Dashboard(1, threads = listOf(dashboardRow))))
                        path.endsWith("/hello") -> MockResponse().setBody("""{"api":1,"deviceId":"0123456789ab","sendText":true}""")
                        path.endsWith("/chat") -> { chats.incrementAndGet(); MockResponse().setBody(transcript) }
                        path.endsWith("/message") -> {
                            posts += path to request.body.readUtf8()
                            MockResponse().setBody("""{"sent":true}""")
                        }
                        path.endsWith("/answer") -> {
                            posts += path to request.body.readUtf8()
                            answerError?.let { (code, message) ->
                                return MockResponse().setResponseCode(code).setBody(AsbJson.encodeToString(mapOf("error" to message)))
                            }
                            if (clearOnAnswer) dashboardRow = dashboardRow.copy(question = null, approval = null)
                            MockResponse().setBody("""{"answered":true}""")
                        }
                        else -> MockResponse().setResponseCode(404)
                    }
                }
            }
        }
        api = tls.api()
        model = SessionsViewModel(api, "Test PC")
    }

    @After fun stop() = tls.shutdown()

    private fun show(shown: Thread) {
        dashboardRow = shown
        compose.setContent {
            SessionDashboardPoll(model)
            val state = model.state.collectAsState().value
            val current = if (state.dashboard == null) shown else state.dashboard.threads.firstOrNull { it.id == shown.id }
            Box(Modifier.fillMaxWidth().height(viewportHeight.value)) {
                ChatScreen(api, "", shown.id, current, listOfNotNull(current), onBack = {}, requestModel = model, offline = state.offline)
            }
        }
    }

    private fun displayed(text: String) = compose.onAllNodesWithText(text).fetchSemanticsNodes().isNotEmpty()
    private fun waitFor(condition: () -> Boolean) = compose.waitUntil(20_000) {
        Shadows.shadowOf(Looper.getMainLooper()).idle()
        condition()
    }
    private fun waitForText(text: String) = waitFor { displayed(text) }
    private fun textField(label: String) = compose.onNode(hasText(label) and hasSetTextAction())
    // The Send of a card has the word; the composer's Send is an icon with the description.
    private fun enabledSend(button: SemanticsMatcher = hasText("Send")): SemanticsNodeInteraction {
        val send = button and hasClickAction() and isEnabled()
        waitFor { compose.onAllNodes(send).fetchSemanticsNodes().size == 1 }
        return compose.onNode(send)
    }
    private fun assertPost(index: Int, body: String, id: String = row.id) {
        assertEquals("/phone/v1/threads/$id/answer", posts[index].first)
        assertEquals(AsbJson.decodeFromString<JsonObject>(body), AsbJson.decodeFromString<JsonObject>(posts[index].second))
    }

    @Test fun approvalArmsAfterOneSecondAndDenyKeepsItsNoteAndResult() {
        clearOnAnswer = true
        show(row.copy(approval = approval))
        val deny = compose.onNodeWithText("Deny")
        deny.assertIsNotEnabled()
        // The first chat scroll moves Deny and restarts its one-second guard.
        waitForText("Last turn")
        textField("Note for the agent (sent with Deny)").performTextInput("Use a different tool")
        compose.mainClock.advanceTimeBy(1_100)
        deny.assertIsEnabled()
        compose.runOnIdle { viewportHeight.value = 630.dp }
        deny.assertIsNotEnabled()
        compose.mainClock.advanceTimeBy(1_100)
        deny.assertIsEnabled().performClick()
        waitFor { posts.size == 1 && model.state.value.dashboard?.threads?.single()?.approval == null && displayed("Sent") }
        assertPost(0, """{"requestId":"${approval.requestId}","decision":"deny","note":"Use a different tool"}""")
        deny.assertIsNotEnabled()
        assertNull(model.state.value.banner)
    }

    @Test fun sendOnlyRowShowsItsApprovalAndThePcRefusalStaysOnTheCard() {
        val agy = row.copy(id = "agy-test", provider = "antigravity", canMessage = true, approval = approval,
            undelivered = listOf(UndeliveredMessage(1, "agy-not-at-stop", "Earlier message")))
        answerError = 404 to ROUTE_NOT_AVAILABLE
        show(agy)
        compose.onNodeWithText(SEND_ONLY_NOTE).assertIsDisplayed()
        compose.mainClock.advanceTimeBy(1_100)
        compose.onNodeWithText("Allow once").assertIsEnabled().performClick()
        waitForText("Approvals are off on the PC.")
        assertPost(0, """{"requestId":"${approval.requestId}","decision":"allow"}""", agy.id)
        compose.onNodeWithText("Allow once").assertIsNotEnabled()
        assertEquals(0, chats.get())
    }

    @Test fun messageAndAnswerHaveSeparateFieldsAndRoutes() {
        show(row.copy(question = question, canMessage = true))
        val message = compose.onNode(hasContentDescription("Message (not the answer)") and hasSetTextAction())
        message.performTextInput("A new message")
        enabledSend(hasContentDescription("Send")).performClick()
        waitFor { posts.size == 1 && displayed(MESSAGE_SENT) }
        val body = AsbJson.decodeFromString<JsonObject>(posts[0].second)
        assertEquals("/phone/v1/threads/${row.id}/message", posts[0].first)
        assertEquals(JsonPrimitive("A new message"), body["text"])
        assertTrue("answers" !in body)
        compose.onNodeWithText("Yes").performClick()
        textField("Other").performTextInput("An answer")
        enabledSend().performClick()
        waitForText("Sent")
        assertPost(1, """{"requestId":"${question.requestId}","answers":[{"selected":["Yes"],"other":"An answer"}]}""")
    }
    private val nextStep = question.copy(questions = listOf(question.questions[0].copy(multiSelect = false)), kind = "next-step")
    private fun turns(vararg owner: Int) = (listOf("""{"role":"assistant","text":"Last turn","atMs":5,"cut":false}""") +
        owner.map { """{"role":"user","text":"Yes","atMs":$it,"cut":false}""" }).joinToString(",", """{"turns":[""", """],"more":false}""")
    private fun answerNextStep() {
        transcript = turns(1)
        show(row.copy(question = nextStep))
        waitForText("Last turn")
        compose.onNode(hasText("Yes") and hasClickAction()).performClick()
        enabledSend().performClick()
    }
    private fun waitForChatReads(count: Int) = (chats.get() + count).let { target -> waitFor { chats.get() >= target } }

    @Test fun aSentNextStepCardEndsWhenItsAnswerIsATurn() {
        answerNextStep()
        waitForText("Sent")
        // The same words in an older turn are not the answer.
        waitForChatReads(2)
        compose.onNodeWithText("Proceed?").assertExists()
        transcript = turns(1, 6)
        waitFor { !displayed("Proceed?") }
        assertNotNull(model.state.value.dashboard?.threads?.single()?.question)
        // The end stays when the turn leaves the page.
        transcript = turns()
        waitForChatReads(2)
        compose.onNodeWithText("Proceed?").assertDoesNotExist()
    }

    @Test fun aSentNextStepCardEndsWhenThePcHasNoQuestionMore() {
        clearOnAnswer = true
        answerNextStep()
        waitFor { posts.size == 1 && !displayed("Proceed?") }
    }

    @Test fun aNextStepAnswerThatFailedKeepsItsCard() {
        answerError = 409 to "Cannot send now. Answer on the PC."
        answerNextStep()
        waitForText("Cannot send now. Answer on the PC.")
        transcript = turns(1, 6)
        dashboardRow = row
        model.refresh()
        waitForChatReads(2)
        waitFor { model.state.value.dashboard?.threads?.single()?.question == null }
        compose.onNodeWithText("Proceed?").assertExists()
        compose.onNodeWithText("Cannot send now. Answer on the PC.").assertExists()
    }
}
