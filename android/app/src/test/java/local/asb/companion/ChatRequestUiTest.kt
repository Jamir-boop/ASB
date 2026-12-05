package local.asb.companion

import android.app.Application
import android.os.Looper
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.unit.dp
import java.net.InetAddress
import java.util.Collections
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import local.asb.companion.data.*
import local.asb.companion.net.AsbApi
import local.asb.companion.net.MemoryPaths
import local.asb.companion.net.REPLACED_REQUEST
import local.asb.companion.net.ROUTE_NOT_AVAILABLE
import local.asb.companion.net.sha256Hex
import local.asb.companion.ui.*
import okhttp3.mockwebserver.*
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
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

    private lateinit var server: MockWebServer
    private lateinit var api: AsbApi
    private lateinit var model: SessionsViewModel
    private val posts = Collections.synchronizedList(mutableListOf<Pair<String, String>>())
    private val chats = AtomicInteger()
    private val viewportHeight = mutableStateOf(873.dp)
    private val question = PhoneQuestion("a".repeat(32), listOf(QuestionItem("Proceed?", "", listOf(QuestionOption("Yes")),
        multiSelect = true, allowOther = true)))
    private val nextStep = question.copy(kind = "next-step", questions = question.questions.map { it.copy(multiSelect = false) })
    private val approval = PhoneApproval("b".repeat(32), "tool", "Allow Bash?",
        listOf(ApprovalItem("Command", "echo made-up", mono = true)), note = true)
    private val row = Thread(id = "local_1", title = "Made-up chat", provider = "claude-desktop-code")
    @Volatile private var dashboardRow = row
    @Volatile private var renderedRow: Thread? = null
    @Volatile private var answerError: Pair<Int, String>? = null
    @Volatile private var clearOnAnswer = false
    @Volatile private var transcript = """{"turns":[{"role":"assistant","text":"Last turn","atMs":1,"cut":false}],"more":false}"""

    @Before fun start() {
        val certificate = HeldCertificate.Builder().commonName("ASB chat request test").ecdsa256().build()
        server = MockWebServer().apply {
            useHttps(HandshakeCertificates.Builder().heldCertificate(certificate).build().sslSocketFactory(), false)
            dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse {
                    val path = request.requestUrl!!.encodedPath
                    return when {
                        path.endsWith("/dashboard") -> MockResponse().setBody(AsbJson.encodeToString(Dashboard(1, threads = listOf(dashboardRow))))
                        path.endsWith("/hello") -> MockResponse().setBody("""{"api":1,"deviceId":"0123456789ab","sendText":true,"message":true}""")
                        path.endsWith("/chat") -> {
                            chats.incrementAndGet()
                            MockResponse().setBody(transcript)
                        }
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
            start(InetAddress.getByName("127.0.0.1"), 0)
        }
        api = AsbApi(MemoryPaths(listOf(Endpoint("lan", "127.0.0.1"))), server.port,
            sha256Hex(certificate.certificate.encoded), "t".repeat(43))
        model = SessionsViewModel(api, "Test PC")
    }

    @After fun stop() = server.shutdown()

    private fun show(shown: Thread) {
        dashboardRow = shown
        compose.setContent {
            SessionDashboardPoll(model)
            val state = model.state.collectAsState().value
            val current = if (state.dashboard == null) shown else state.dashboard.threads.firstOrNull { it.id == shown.id }
            SideEffect { renderedRow = current }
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
    private fun update(shown: Thread) {
        dashboardRow = shown
        compose.runOnIdle { model.refresh() }
        waitFor { renderedRow?.let {
            it.id == shown.id && it.title == shown.title && it.question == shown.question && it.approval == shown.approval
        } == true }
    }
    private fun textField(label: String) = compose.onNode(hasText(label) and hasSetTextAction())
    private fun enabledSend(): SemanticsNodeInteraction {
        val send = hasText("Send") and hasClickAction() and isEnabled()
        waitFor { compose.onAllNodes(send).fetchSemanticsNodes().size == 1 }
        return compose.onNode(send)
    }
    private fun chooseYes() = compose.onNodeWithText("Yes").performClick()
    private fun assertPost(index: Int, body: String, id: String = row.id) {
        assertEquals("/phone/v1/threads/$id/answer", posts[index].first)
        assertEquals(AsbJson.decodeFromString<JsonObject>(body), AsbJson.decodeFromString<JsonObject>(posts[index].second))
    }

    @Test fun bothCardsFollowTheLastTurnInApprovalThenQuestionOrder() {
        show(row.copy(approval = approval, question = question))
        waitForText("Last turn")
        assertTrue(compose.onNodeWithText("Last turn").getUnclippedBoundsInRoot().top <
            compose.onNodeWithText("Allow Bash?").getUnclippedBoundsInRoot().top)
        assertTrue(compose.onNodeWithText("Allow Bash?").getUnclippedBoundsInRoot().top <
            compose.onNodeWithText("Proceed?").getUnclippedBoundsInRoot().top)
    }

    @Test fun approvalArmsAfterOneSecondAndDenyKeepsItsNoteAndResult() {
        clearOnAnswer = true
        show(row.copy(approval = approval))
        val deny = compose.onNodeWithText("Deny")
        deny.assertIsNotEnabled()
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
        compose.onAllNodesWithText("Sent").assertCountEquals(1)
        assertNull(model.state.value.banner)
    }

    @Test fun sendOnlyRowShowsItsApprovalAndThePcRefusalStaysOnTheCard() {
        val agy = row.copy(id = "agy-test", provider = "antigravity", canMessage = true, approval = approval,
            undelivered = listOf(UndeliveredMessage(1, "agy-not-at-stop", "Earlier message")))
        answerError = 404 to ROUTE_NOT_AVAILABLE
        show(agy)
        compose.onNodeWithText(SEND_ONLY_NOTE).assertIsDisplayed()
        assertTrue(compose.onNodeWithText("Not delivered", substring = true).getUnclippedBoundsInRoot().top <
            compose.onNodeWithText("Allow Bash?").getUnclippedBoundsInRoot().top)
        compose.mainClock.advanceTimeBy(1_100)
        compose.onNodeWithText("Allow once").assertIsEnabled().performClick()
        waitForText("Approvals are off on the PC.")
        assertPost(0, """{"requestId":"${approval.requestId}","decision":"allow"}""", agy.id)
        compose.onNodeWithText("Allow once").assertIsNotEnabled()
        assertEquals(0, chats.get())
        assertNull(model.state.value.banner)
    }

    @Test fun questionDraftSurvivesBothPollsAndOnlyReplacesOnANewRequestId() {
        val shown = row.copy(question = question)
        show(shown)
        chooseYes()
        textField("Other").performTextInput("Draft answer")
        waitForText("Last turn")
        val before = chats.get()
        compose.mainClock.advanceTimeBy(5_100)
        waitFor { chats.get() > before }
        update(shown.copy(title = "Renamed by dashboard"))
        compose.onNodeWithText("Yes").assertIsOn()
        textField("Draft answer").assertExists()
        update(shown.copy(question = question.copy(requestId = "c".repeat(32))))
        textField("Draft answer").assertDoesNotExist()
        compose.onNodeWithText("Send").assertIsNotEnabled()
    }

    @Test fun messageAndAnswerHaveSeparateFieldsAndRoutes() {
        show(row.copy(question = question, canMessage = true))
        val message = textField("Message (not the answer)")
        message.assertIsNotFocused()
        textField("Other").assertIsNotFocused()
        message.performTextInput("A new message")
        enabledSend().performClick()
        waitFor { posts.size == 1 && displayed(MESSAGE_SENT) }
        val body = AsbJson.decodeFromString<JsonObject>(posts[0].second)
        assertEquals("/phone/v1/threads/${row.id}/message", posts[0].first)
        assertEquals(JsonPrimitive("A new message"), body["text"])
        assertTrue("answers" !in body)
        chooseYes()
        textField("Other").performTextInput("An answer")
        enabledSend().performClick()
        waitForText("Sent")
        assertPost(1, """{"requestId":"${question.requestId}","answers":[{"selected":["Yes"],"other":"An answer"}]}""")
    }

    @Test fun anUnansweredQuestionThatClearsStaysClosedUntilReplaced() {
        show(row.copy(question = question))
        waitForText("Last turn")
        update(row)
        waitForText(QUESTION_CLOSED)
        compose.onNodeWithText(QUESTION_CLOSED).assertIsDisplayed()
        compose.onNodeWithText("Send").assertIsNotEnabled()
        update(row.copy(question = question.copy(requestId = "d".repeat(32))))
        compose.onNodeWithText(QUESTION_CLOSED).assertDoesNotExist()
        chooseYes()
        enabledSend().assertIsDisplayed()
    }

    @Test fun blockedNextStepOnAMemberRowShowsTheReasonWithoutSend() {
        show(row.copy(id = "m:aaaaaaaaaaaaaaaa:local_1", question = nextStep.copy(live = false, unavailable = "Answer on the PC.")))
        compose.onNodeWithText("Answer on the PC.").assertIsDisplayed()
        compose.onNodeWithText("Send").assertDoesNotExist()
    }

    @Test fun nextStepResultYieldsToItsPhoneTurn() {
        show(row.copy(question = nextStep))
        compose.onNodeWithText(NEXT_STEP_HELP).assertIsDisplayed()
        chooseYes()
        enabledSend().performClick()
        waitForText("Sent")
        val before = chats.get()
        transcript = """{"turns":[{"role":"peer","name":"Phone","text":"[Sent from the owner's phone (test) through ASB. It answers your question: \"Proceed?\"]\nYes","atMs":2,"cut":false,"fromPhone":true}],"more":false}"""
        compose.mainClock.advanceTimeBy(5_100)
        waitFor { chats.get() > before && displayed("You, from the phone") }
        compose.onNodeWithText("Sent").assertDoesNotExist()
        compose.onNodeWithText("Proceed?").assertDoesNotExist()
    }

    @Test fun conflictLinesStayInTheCardAndANewIdResetsTheCard() {
        show(row.copy(question = nextStep))
        listOf(QUESTION_CLOSED, REPLACED_REQUEST, "The session asks another question. Answer that one first.")
            .forEachIndexed { index, line ->
                if (index > 0) update(row.copy(question = nextStep.copy(requestId = "$index".repeat(32))))
                answerError = 409 to line
                chooseYes()
                enabledSend().performClick()
                waitForText(line)
                compose.onNodeWithText("Send").assertIsNotEnabled()
                compose.onAllNodesWithText(line).assertCountEquals(1)
                assertNull(model.state.value.banner)
            }
        assertEquals(3, posts.size)
    }

    @Test fun openingWithARequestShowsItsHeadingAfterTheTranscriptLoads() {
        transcript = longTranscript()
        show(row.copy(approval = approval))
        waitFor { chats.get() > 0 && displayed("Allow Bash?") }
        compose.onNodeWithText("Allow Bash?").assertIsDisplayed()
    }

    @Test fun arrivalAtEndScrollsToTheRequest() {
        transcript = longTranscript()
        show(row)
        waitFor { displayed("Turn 40") && !displayed(JUMP_TO_LATEST) }
        update(row.copy(question = question))
        waitForText("Proceed?")
        compose.onNodeWithText("Proceed?").assertIsDisplayed()
    }

    @Test fun arrivalAboveTheEndKeepsTheReaderThereUntilJump() {
        transcript = longTranscript()
        show(row)
        waitFor { displayed("Turn 40") && !displayed(JUMP_TO_LATEST) }
        compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex)).performScrollToIndex(0)
        update(row.copy(question = question))
        waitForText(JUMP_TO_LATEST_NEW_REPLY)
        compose.onNodeWithText("Turn 1").assertIsDisplayed()
        compose.onNodeWithText(JUMP_TO_LATEST_NEW_REPLY).performClick()
        waitForText("Proceed?")
        compose.onNodeWithText("Proceed?").assertIsDisplayed()
    }

    @Test fun arrivalDoesNotScrollWhileAReaderHoldsTheList() {
        transcript = longTranscript()
        show(row)
        waitFor { displayed("Turn 40") && !displayed(JUMP_TO_LATEST) }
        val list = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex))
        list.performTouchInput { down(center) }
        try {
            update(row.copy(question = question))
            waitForText(JUMP_TO_LATEST_NEW_REPLY)
            compose.onNodeWithText("Proceed?").assertDoesNotExist()
        } finally {
            list.performTouchInput { up() }
        }
        compose.onNodeWithText(JUMP_TO_LATEST_NEW_REPLY).performClick()
        waitForText("Proceed?")
    }

    private fun longTranscript(): String = (1..40).joinToString(",", "{\"turns\":[", "],\"more\":false}") {
        """{"role":"assistant","text":"Turn $it","atMs":$it,"cut":false}"""
    }
}
