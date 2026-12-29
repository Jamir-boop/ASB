package local.asb.companion

import android.app.Application
import android.os.Looper
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsNotSelected
import androidx.compose.ui.test.assertIsOff
import androidx.compose.ui.test.assertIsOn
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasText
import androidx.compose.ui.graphics.toPixelMap
import androidx.compose.ui.test.captureToImage
import java.util.concurrent.TimeUnit
import java.util.concurrent.CountDownLatch
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import java.util.Collections
import kotlinx.serialization.encodeToString
import local.asb.companion.data.ApprovalItem
import local.asb.companion.data.AsbJson
import local.asb.companion.data.Dashboard
import local.asb.companion.data.PhoneApproval
import local.asb.companion.data.PhoneQuestion
import local.asb.companion.data.QuestionItem
import local.asb.companion.data.QuestionOption
import local.asb.companion.data.Thread
import local.asb.companion.net.ROUTE_NOT_AVAILABLE
import local.asb.companion.ui.InspectorRequestCards
import local.asb.companion.ui.QuestionCardPanel
import local.asb.companion.ui.hexColor
import local.asb.companion.data.Palette
import local.asb.companion.data.selectedOptionColor
import local.asb.companion.ui.SessionsViewModel
import local.asb.companion.ui.keptApproval
import local.asb.companion.ui.keptQuestion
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
import org.robolectric.Shadows
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/** Working-path and per-phone-rights refusal UI tests for InspectorRequestCards. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [36], application = Application::class)
class RequestCardsUiTest {
    @get:Rule val compose = createComposeRule()

    private lateinit var tls: TlsTestServer
    private lateinit var model: SessionsViewModel
    private val answers = Collections.synchronizedList(mutableListOf<String>())
    @Volatile private var reply: (String) -> MockResponse? = { null }
    private var dismissed = 0
    private val question = PhoneQuestion("a".repeat(32), listOf(QuestionItem("Made-up question?", "", listOf(QuestionOption("Yes")))))
    private val approval = PhoneApproval("c".repeat(32), "tool", "Allow Bash?", listOf(ApprovalItem("Command", "echo made-up", mono = true)))
    private val row = Thread(id = "local_1", provider = "claude-desktop-code", title = "Made-up chat", state = "waiting",
        actionRequired = true, question = question, approval = approval)

    @Before fun start() {
        tls = TlsTestServer.start("ASB request cards test") {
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
        }
        model = SessionsViewModel(tls.api(), "Test PC")
    }

    @After fun stop() = tls.shutdown()

    private fun show(shown: Thread = row) {
        compose.setContent {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                InspectorRequestCards(shown, keptApproval(null, shown.approval), keptQuestion(null, shown.question), false, model,
                    Color.Black, Color.DarkGray, Color(0xffeeeeee)) { dismissed += 1 }
            }
        }
        compose.mainClock.advanceTimeBy(1_100)
    }

    private fun waitFor(condition: () -> Boolean) = compose.waitUntil(20_000) {
        Shadows.shadowOf(Looper.getMainLooper()).idle()
        condition()
    }

    private fun shown(text: String) = compose.onAllNodesWithText(text).fetchSemanticsNodes().isNotEmpty()

    private fun answerQuestion() {
        compose.onNodeWithText("Yes").performScrollTo().performClick()
        compose.onNodeWithText("Send").performScrollTo().performClick()
    }

    @Test fun optionsMergeTheirDescriptionsAndExposeSelectionAndDisabledState() {
        val choices = question.copy(questions = listOf(
            QuestionItem("Pick one", options = listOf(QuestionOption("Yes", "Accept"), QuestionOption("No"))),
            QuestionItem("Pick several", options = listOf(QuestionOption("A", "First"), QuestionOption("B")), multiSelect = true),
        ))
        val closed = mutableStateOf(false)
        compose.setContent {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                QuestionCardPanel(row.id, choices, closed.value, false, model, Color.Black, Color.DarkGray, Color.White, null) {}
            }
        }
        val radio = SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.RadioButton)
        val checkbox = SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.Checkbox)
        compose.onAllNodes(radio).assertCountEquals(2)
        compose.onAllNodes(checkbox).assertCountEquals(2)
        val yes = compose.onNodeWithText("Yes").assert(radio).assert(hasText("Accept"))
        val first = compose.onNodeWithText("A").assert(checkbox).assert(hasText("First"))
        yes.assertIsNotSelected().performScrollTo().performClick().assertIsSelected()
        compose.onNodeWithText("No").assert(radio).performScrollTo().performClick().assertIsSelected()
        yes.assertIsNotSelected()
        first.assertIsOff().performScrollTo().performClick().assertIsOn()
        compose.onNodeWithText("B").assert(checkbox).performScrollTo().performClick().assertIsOn()
        first.assertIsOn()
        compose.runOnIdle { closed.value = true }
        yes.assertIsNotEnabled()
        first.assertIsNotEnabled().assertIsOn()
    }

    // TalkBack reads one node per option: one merged node with the role, state, label, and description, and no second
    // node from the inner RadioButton or Checkbox (they have no callback). The role is set once (counted in the raw tree).
    @Test fun eachOptionIsOneAccessibilityNodeAndIsDisabledWhileTheAnswerSends() {
        val choices = question.copy(questions = listOf(
            QuestionItem("Pick one", options = listOf(QuestionOption("Yes", "Accept"), QuestionOption("No"))),
            QuestionItem("Pick several", options = listOf(QuestionOption("A", "First"), QuestionOption("B")), multiSelect = true),
        ))
        val held = CountDownLatch(1)
        reply = { held.await(20, TimeUnit.SECONDS); null }
        compose.setContent {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                QuestionCardPanel(row.id, choices, false, false, model, Color.Black, Color.DarkGray, Color.White, null) {}
            }
        }
        val radio = SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.RadioButton)
        val checkbox = SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.Checkbox)
        val stateful = SemanticsMatcher.keyIsDefined(SemanticsProperties.Selected) or
            SemanticsMatcher.keyIsDefined(SemanticsProperties.ToggleableState)
        for ((label, description, role) in listOf(Triple("Yes", "Accept", radio), Triple("A", "First", checkbox))) {
            compose.onAllNodesWithText(label).assertCountEquals(1)
            compose.onNodeWithText(label).assert(role).assert(hasText(description)).assert(hasClickAction()).assertIsEnabled()
        }
        compose.onNodeWithText("Yes").assertIsNotSelected()
        compose.onNodeWithText("A").assertIsOff()
        // Raw tree: exactly one role and one state holder per option, so neither is set twice.
        compose.onAllNodes(radio, useUnmergedTree = true).assertCountEquals(2)
        compose.onAllNodes(checkbox, useUnmergedTree = true).assertCountEquals(2)
        compose.onAllNodes(stateful, useUnmergedTree = true).assertCountEquals(4)
        compose.onAllNodes(stateful and hasClickAction(), useUnmergedTree = true).assertCountEquals(4)
        compose.onNodeWithText("Yes").performScrollTo().performClick().assertIsSelected()
        compose.onNodeWithText("A").performScrollTo().performClick().assertIsOn()
        compose.onNodeWithText("Send").performScrollTo().performClick()
        waitFor { answers.size == 1 }
        for (label in listOf("Yes", "No", "A", "B")) compose.onNodeWithText(label).assertIsNotEnabled()
        compose.onNodeWithText("Yes").assertIsSelected()
        compose.onNodeWithText("A").assertIsOn()
        held.countDown()
    }

    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    @Test fun aSelectedOptionKeepsItsOwnFillWhileTheCardIsDisabled() {
        val choices = question.copy(questions = listOf(
            QuestionItem("Pick one", options = listOf(QuestionOption("Yes"), QuestionOption("No"))),
            QuestionItem("Pick several", options = listOf(QuestionOption("A"), QuestionOption("B")), multiSelect = true),
        ))
        val held = CountDownLatch(1)
        reply = { held.await(20, TimeUnit.SECONDS); null }
        compose.setContent {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                QuestionCardPanel(row.id, choices, false, false, model, Color.Black, Color.DarkGray, Color.White, null) {}
            }
        }
        compose.onNodeWithText("Yes").performScrollTo().performClick()
        compose.onNodeWithText("A").performScrollTo().performClick()
        compose.onNodeWithText("Send").performScrollTo().performClick()
        waitFor { answers.size == 1 }
        // A pixel at the right end of each row, where no text is: the fill of the option.
        fun fill(label: String): Color {
            val image = compose.onNodeWithText(label).performScrollTo().assertIsNotEnabled().captureToImage()
            return image.toPixelMap()[image.width - 24, image.height / 2]
        }
        val palette = Palette()
        val disabledSelected = hexColor(selectedOptionColor(palette.background, palette.accent, minimumContrast = 1.3))
        for ((selected, unselected) in listOf("Yes" to "No", "A" to "B")) {
            assertEquals(selected, disabledSelected, fill(selected))
            assertTrue("$selected vs $unselected", fill(selected) != fill(unselected))
        }
        held.countDown()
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
        assertEquals(0, dismissed)
    }

    @Test fun approvalsOffLeaveTheApprovalReadOnlyAndTheQuestionAnswerable() {
        reply = { body -> if (body.contains("\"decision\"")) MockResponse().setResponseCode(404).setBody("""{"error":"$ROUTE_NOT_AVAILABLE"}""") else null }
        show()
        compose.onNodeWithText("Allow once").performScrollTo().performClick()
        waitFor { shown("Approvals are off on the PC.") }
        answerQuestion()
        waitFor { answers.size == 2 && shown("Sent") }
        assertTrue(answers[1].contains(question.requestId))
        assertEquals(0, dismissed)
    }
}
