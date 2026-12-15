package local.asb.companion

import android.app.Application
import android.provider.Settings
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Text
import androidx.compose.runtime.*
import androidx.compose.runtime.snapshots.Snapshot
import androidx.compose.ui.*
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.toPixelMap
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.boundsInWindow
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.ProgressBarRangeInfo
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.dp
import local.asb.companion.data.*
import local.asb.companion.data.Thread
import local.asb.companion.net.*
import local.asb.companion.ui.*
import local.asb.companion.ui.Composer
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [36], application = Application::class, qualifiers = "w380dp-h840dp-mdpi")
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@OptIn(ExperimentalTestApi::class)
class MotionUiTest {
    private val resolver get() = RuntimeEnvironment.getApplication().contentResolver
    private val scale = object : MotionDurationScale {
        override val scaleFactor get() = Settings.Global.getFloat(resolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f)
    }
    @get:Rule val compose = createComposeRule(effectContext = scale)

    private fun motion(value: Float) {
        Settings.Global.putFloat(resolver, Settings.Global.ANIMATOR_DURATION_SCALE, value)
    }

    private fun show(content: @Composable () -> Unit) {
        compose.mainClock.autoAdvance = false
        compose.setContent { AsbTheme(Palette()) { content() } }
        frame()
    }

    private fun frame(ms: Long = 16) {
        compose.runOnIdle { Snapshot.sendApplyNotifications() }
        compose.mainClock.advanceTimeBy(ms, ignoreFrameDuration = true)
        compose.waitForIdle()
    }

    private fun pixel(x: Int, y: Int) = compose.onRoot().captureToImage().toPixelMap()[x, y]

    @Test fun backKeepsBottomTextInsideFullViewport() {
        var height = 0f
        var screen by mutableStateOf(Screen.CHAT)
        show {
            ScreenLayers(screen, {}, {
                Box(Modifier.fillMaxSize().onGloballyPositioned { height = it.boundsInWindow().height }) {
                    Text("Last line", Modifier.align(Alignment.BottomStart).background(Color.Red))
                }
            })
        }
        val bottom = compose.onRoot().fetchSemanticsNode().size.height - 2
        screen = Screen.SESSIONS
        frame(100)
        assertEquals(bottom + 2f, height, 0f)
        val background = pixel(30, bottom)
        assertTrue(background.red > .5f && background.green < .5f)
        motion(0f)
        frame(64)
        compose.onNodeWithText("Last line").assertDoesNotExist()
    }

    @Test fun reversalSnapsAndInsertionSlides() {
        val first = listOf("a", "b", "c").map { Thread(id = it) }
        var rows by mutableStateOf(first)
        show {
            val reordered = rememberReorderedRows(rows)
            val fade = rememberCardFade(true)
            LazyColumn {
                items(rows, key = { it.id }) {
                    Text(it.id, cardMotion(it.id in reordered, fade).height(50.dp))
                }
            }
        }
        fun top() = compose.onNodeWithText("c").fetchSemanticsNode().boundsInRoot.top
        rows = first.reversed()
        frame()
        assertEquals(0f, top(), 0f)
        frame()
        rows = rows.take(1) + Thread(id = "new") + rows.drop(1)
        fun middle() = compose.onNodeWithText("b").fetchSemanticsNode().boundsInRoot.top
        frame(96)
        assertTrue("middle=${middle()}", middle() > 50f && middle() < 100f)
        motion(0f)
        frame(64)
        assertEquals(100f, middle(), 0f)
    }

    @Test fun liveReductionStopsPulseAndLightsBothEnds() {
        lateinit var alpha: () -> Float
        val delivery = DeliveryMotion()
        delivery.lights.value = listOf(MessageFlight(Message("a", "b"), 0, 900.0, false))
        show {
            val reduced = rememberReducedMotion()
            alpha = rememberWorkingAlpha(reduced, true)
            LaunchedEffect(reduced) {
                if (reduced) delivery.stop(100)
            }
        }
        frame(480)
        assertTrue(alpha() < 1f)
        motion(0f)
        frame(64)
        assertEquals(1f, alpha())
        assertTrue(delivery.lights.value.isEmpty())
        assertEquals(mapOf("a" to 2100L, "b" to 2100L), delivery.highlights.value)
        motion(1f)
        frame(64)
        assertTrue(delivery.lights.value.isEmpty())
    }

    @Test fun pendingStartsReadableAndReducedStartsAtRest() {
        var second by mutableStateOf(false)
        show {
            Box(Modifier.fillMaxSize().background(Color.Black)) {
                key(second) { Box(Modifier.appearOnce().size(48.dp).background(Color.White)) }
            }
        }
        assertTrue(pixel(10, 20).red >= .69f)
        assertEquals(Color.Black, pixel(10, 1))
        motion(0f)
        second = true
        frame()
        assertEquals(Color.White, pixel(10, 1))
    }

    @Test fun foldsTakeFinalHeightInOneFrame() {
        var expanded by mutableStateOf(false)
        val turn = ChatTurn("tool", "Run", "some long description ".repeat(12), 0, false)
        show {
            Column {
                Box(Modifier.testTag("code")) {
                    ChatMarkdown("```\n" + (1..25).joinToString("\n") + "\n```", activityColors(),
                        if (expanded) setOf("/0") else emptySet(), {})
                }
                Box(Modifier.testTag("tool")) {
                    ChatToolRun(ChatEntry.Tools(listOf(turn), 1, 0, 0, 0), false, {}, activityColors(), false)
                }
            }
        }
        fun heights() = listOf("code", "tool").map { compose.onNodeWithTag(it).fetchSemanticsNode().size.height }
        frame(64)
        val initial = heights()
        compose.onNodeWithContentDescription("Tool description, collapsed").performClick()
        expanded = true
        frame()
        val open = heights()
        assertTrue("$initial to $open", open.indices.all { open[it] > initial[it] })
        frame(600)
        assertEquals(open, heights())
        motion(0f)
        compose.onNodeWithContentDescription("Tool description, expanded").performClick()
        expanded = false
        frame()
        assertEquals(initial, heights())
    }

    @Test fun offlineRevealsStateFirst() {
        var visible by mutableStateOf(false)
        show { Box(Modifier.fillMaxSize()) { OfflineBand(visible, rememberReducedMotion(), "2 min", true, {}) } }
        visible = true
        frame(96)
        compose.onNodeWithText("Offline").assertIsDisplayed()
        val first = compose.onNodeWithText("Offline").fetchSemanticsNode().boundsInRoot
        motion(0f)
        frame(64)
        assertEquals(first, compose.onNodeWithText("Offline").fetchSemanticsNode().boundsInRoot)
        visible = false
        frame(64)
        compose.onNodeWithText("Offline").assertIsNotDisplayed()
    }

    @Test fun marksAndPreviewLights() {
        assertEquals(1f, cornerStartAlpha("question", true))
        assertEquals(0f, cornerStartAlpha("pin", true))
        assertEquals(1f, cornerStartAlpha("pin", false))
        for (expected in listOf(emptySet(), setOf(0), setOf(1), setOf(0, 1))) {
            val lights = previewLights(0 in expected, 1 in expected)
            assertEquals(expected, lights)
            assertSame(lights, previewLights(0 in expected, 1 in expected))
        }
    }

    private val question = PhoneQuestion("a".repeat(32), listOf(QuestionItem("Format?",
        options = listOf(QuestionOption("PNG"), QuestionOption("PDF")), allowOther = false)))
    private val draft = mutableStateOf(QuestionCard(question))

    @Composable
    private fun AnswerPanel() {
        val colors = activityColors()
        val model = remember { SessionsViewModel(AsbApi(MemoryPaths(emptyList()), 1, "0".repeat(64)), "Sample") }
        QuestionCardPanel("sample", question, false, false, model, colors.text, colors.muted, colors.track,
            draft, showResultOnCard = { true }, onDone = {})
    }

    @Test fun answerEntersOpaqueAndKeepsOptionNode() {
        var visible by mutableStateOf(false)
        show {
            LazyColumn(Modifier.fillMaxSize()) {
                if (visible) item { AnswerPanel() }
            }
        }
        visible = true
        frame()
        val option = compose.onNodeWithText("PNG")
        val initial = option.captureToImage().toPixelMap()[24, 8]
        frame(480)
        assertEquals(initial, option.captureToImage().toPixelMap()[24, 8])
        val id = option.fetchSemanticsNode().id
        option.performClick()
        frame()
        option.assertIsSelected()
        assertEquals(id, option.fetchSemanticsNode().id)
        compose.onNodeWithText("Send").assertIsEnabled()
    }

    @Test fun answerSendFillEasesUnlessMotionIsOff() {
        show { AnswerPanel() }
        val send = compose.onNodeWithText("Send")
        fun fill(): Color {
            val image = send.captureToImage()
            return image.toPixelMap()[image.width - 24, image.height / 2]
        }
        val disabled = fill()
        draft.value = draft.value.choose(question, 0, "PNG")
        frame()
        send.assertIsEnabled()
        frame(60)
        val middle = fill()
        frame(160)
        val enabled = fill()
        assertTrue("$disabled -> $middle -> $enabled", middle.blue > disabled.blue && middle.blue < enabled.blue)
        motion(0f)
        frame(64)
        draft.value = QuestionCard(question)
        frame()
        assertEquals(disabled, fill())
        compose.onNodeWithText("PNG").performClick()
        frame()
        send.assertIsEnabled()
        assertEquals(enabled, fill())
    }

    @Test fun onlyOneProgressBar() {
        var progress by mutableStateOf<Float?>(.5f)
        show {
            val draft = Composer(attachments = listOf(PickedAttachment("one", "map.png", 1024, { null }, progress = progress)),
                status = ComposerStatus.Sending)
            MessageComposer(draft, false, TextFieldValue(), Mention(), 6000, {}, {}, {}, attach = true)
        }
        val sending = hasProgressBarRangeInfo(ProgressBarRangeInfo.Indeterminate)
        compose.onNode(sending).assertDoesNotExist()
        motion(0f)
        frame(64)
        compose.onNode(hasProgressBarRangeInfo(ProgressBarRangeInfo(.5f, 0f..1f))).assertExists()
        progress = null
        frame(64)
        compose.onNode(sending).assertExists()
    }
}
