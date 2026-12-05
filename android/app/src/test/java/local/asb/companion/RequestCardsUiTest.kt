package local.asb.companion

import android.app.Application
import android.os.Looper
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import java.net.InetAddress
import java.util.Collections
import kotlinx.serialization.encodeToString
import local.asb.companion.data.ApprovalItem
import local.asb.companion.data.AsbJson
import local.asb.companion.data.Dashboard
import local.asb.companion.data.Endpoint
import local.asb.companion.data.PhoneApproval
import local.asb.companion.data.PhoneQuestion
import local.asb.companion.data.QuestionItem
import local.asb.companion.data.QuestionOption
import local.asb.companion.data.Thread
import local.asb.companion.net.AsbApi
import local.asb.companion.net.MemoryPaths
import local.asb.companion.net.REPLACED_REQUEST
import local.asb.companion.net.ROUTE_NOT_AVAILABLE
import local.asb.companion.net.sha256Hex
import local.asb.companion.ui.InspectorRequestCards
import local.asb.companion.ui.SessionsViewModel
import local.asb.companion.ui.keptApproval
import local.asb.companion.ui.keptQuestion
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

/**
 * The request cards of the inspector on a made-up PC: a row with an approval and a question shows both, the approval first, and
 * each card posts its own answer.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [36], application = Application::class)
class RequestCardsUiTest {
    @get:Rule val compose = createComposeRule()

    private lateinit var server: MockWebServer
    private lateinit var model: SessionsViewModel
    private val answers = Collections.synchronizedList(mutableListOf<String>())
    // The PC reply of an answer by its body, or null for 200 answered.
    @Volatile private var reply: (String) -> MockResponse? = { null }
    private var dismissed = 0
    private val question = PhoneQuestion("a".repeat(32), listOf(QuestionItem("Made-up question?", "", listOf(QuestionOption("Yes")))))
    private val approval = PhoneApproval("c".repeat(32), "tool", "Allow Bash?", listOf(ApprovalItem("Command", "echo made-up", mono = true)))
    private val row = Thread(id = "local_1", provider = "claude-desktop-code", title = "Made-up chat", state = "waiting",
        questionPending = true, actionRequired = true, question = question, approval = approval)

    @Before fun start() {
        val certificate = HeldCertificate.Builder().commonName("ASB request cards test").ecdsa256().build()
        server = MockWebServer().apply {
            useHttps(HandshakeCertificates.Builder().heldCertificate(certificate).build().sslSocketFactory(), false)
            dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse = when {
                    request.path.orEmpty().endsWith("/answer") -> {
                        val body = request.body.readUtf8()
                        answers += body
                        reply(body) ?: MockResponse().setBody("""{"answered":true}""")
                    }
                    request.path == "/phone/v1/dashboard" -> MockResponse().setBody(AsbJson.encodeToString(Dashboard(1, threads = listOf(row))))
                    else -> MockResponse().setResponseCode(404).setBody("""{"error":"Unused route."}""")
                }
            }
            start(InetAddress.getByName("127.0.0.1"), 0)
        }
        val api = AsbApi(MemoryPaths(listOf(Endpoint("lan", "127.0.0.1"))), server.port, sha256Hex(certificate.certificate.encoded), "t".repeat(43))
        model = SessionsViewModel(api, "Test PC")
    }

    @After fun stop() = server.shutdown()

    private fun show(shown: Thread = row) {
        compose.setContent {
            // The inspector stacks the cards in a scrolling column.
            Column(Modifier.verticalScroll(rememberScrollState())) {
                InspectorRequestCards(shown, keptApproval(null, shown.approval), keptQuestion(null, shown.question), false, model,
                    Color.Black, Color.DarkGray, Color(0xffeeeeee)) { dismissed += 1 }
            }
        }
        // The approval buttons work 1 s after the card shows.
        compose.mainClock.advanceTimeBy(1_100)
    }

    // The view model resumes on the main looper, which a condition without a node lookup never runs, so each check runs it first.
    private fun waitFor(condition: () -> Boolean) = compose.waitUntil(20_000) {
        Shadows.shadowOf(Looper.getMainLooper()).idle()
        condition()
    }

    private fun shown(text: String) = compose.onAllNodesWithText(text).fetchSemanticsNodes().isNotEmpty()

    private fun answerQuestion() {
        compose.onNodeWithText("Yes").performScrollTo().performClick()
        compose.onNodeWithText("Send").performScrollTo().performClick()
    }

    @Test fun twoCardsShowTheApprovalFirstAndEachPostsItsOwnAnswer() {
        show()
        val approvalTop = compose.onNodeWithText("Allow Bash?").getUnclippedBoundsInRoot().top
        val questionTop = compose.onNodeWithText("Made-up question?").getUnclippedBoundsInRoot().top
        assertTrue("$approvalTop < $questionTop", approvalTop < questionTop)
        answerQuestion()
        waitFor { answers.size == 1 && shown("Sent") }
        compose.onNodeWithText("Allow once").performScrollTo().performClick()
        waitFor { answers.size == 2 && compose.onAllNodesWithText("Sent").fetchSemanticsNodes().size == 2 }
        assertTrue(answers[0].contains(question.requestId) && answers[0].contains("\"answers\""))
        assertTrue(answers[1].contains(approval.requestId) && answers[1].contains("\"decision\":\"allow\""))
        // The other card was still open at each answer, so the inspector stays.
        assertEquals(0, dismissed)
    }

    @Test fun approvalsOffLeaveTheApprovalReadOnlyAndTheQuestionAnswerable() {
        // The PC gateway with Approve requests off and Answer questions on refuses a decision with 404.
        reply = { body -> if (body.contains("\"decision\"")) MockResponse().setResponseCode(404).setBody("""{"error":"$ROUTE_NOT_AVAILABLE"}""") else null }
        show()
        compose.onNodeWithText("Allow once").performScrollTo().performClick()
        waitFor { shown("Approvals are off on the PC.") }
        answerQuestion()
        waitFor { answers.size == 2 && shown("Sent") }
        assertTrue(answers[1].contains(question.requestId))
        assertEquals(0, dismissed)
    }

    @Test fun aReplacedRequestSaysSoAndNotAnsweredOnThePc() {
        reply = { MockResponse().setResponseCode(409).setBody("""{"error":"$REPLACED_REQUEST"}""") }
        show()
        answerQuestion()
        waitFor { shown(REPLACED_REQUEST) }
        assertTrue(!shown("Answered on the PC"))
    }

    @Test fun aRowWithOnlyAnApprovalKeepsOneCardAndClosesTheInspectorAfterItsAnswer() {
        show(row.copy(question = null))
        assertTrue(!shown("Made-up question?"))
        compose.onNodeWithText("Allow once").performScrollTo().performClick()
        waitFor { dismissed == 1 }
    }

    @Test fun aRowWithOnlyAQuestionKeepsOneCardAndClosesTheInspectorAfterItsAnswer() {
        show(row.copy(approval = null, actionRequired = false))
        assertTrue(!shown("Allow Bash?"))
        answerQuestion()
        waitFor { dismissed == 1 }
    }
}
