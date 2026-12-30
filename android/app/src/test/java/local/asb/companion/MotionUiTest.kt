package local.asb.companion

import android.app.Application
import android.provider.Settings
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Text
import androidx.compose.runtime.*
import androidx.compose.runtime.snapshots.Snapshot
import androidx.compose.ui.*
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.graphics.toPixelMap
import androidx.compose.ui.platform.testTag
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

    @Test fun pushPassesTapAndScrollOnlyToChat() {
        var screen by mutableStateOf(Screen.SESSIONS)
        val chat = LazyListState()
        var taps = 0
        show {
            ScreenLayers(screen, {
                Box(Modifier.fillMaxSize().clickable { fail("List took a tap") })
            }) {
                Column {
                    LazyColumn(Modifier.weight(1f).fillMaxWidth(), state = chat) {
                        items(50) { Text("Message $it", Modifier.height(60.dp)) }
                    }
                    Text("Send", Modifier.fillMaxWidth().height(60.dp).clickable { taps++ })
                }
            }
        }
        screen = Screen.CHAT
        frame(80)
        compose.onNodeWithText("Send").performTouchInput { click() }
        compose.onNode(hasScrollAction()).performTouchInput { swipeUp(durationMillis = 64) }
        frame(32)
        assertEquals(1, taps)
        assertTrue(chat.firstVisibleItemIndex > 0)
    }

    @Test fun backPassesTapsAndScrollWhileDetailIsAlive() {
        var screen by mutableStateOf(Screen.CHAT)
        var detailAlive = false
        val list = LazyListState()
        var opened = -1
        show {
            ScreenLayers(screen, {
                LazyColumn(Modifier.fillMaxSize(), state = list) {
                    items(50) { index ->
                        Text("Row $index", Modifier.fillMaxWidth().height(60.dp).clickable { opened = index; screen = Screen.CHAT })
                    }
                }
            }) {
                DisposableEffect(Unit) {
                    detailAlive = true
                    onDispose { detailAlive = false }
                }
                Box(Modifier.fillMaxSize().clickable { fail("Outgoing chat took a tap") })
            }
        }
        screen = Screen.SESSIONS
        frame()
        compose.onNodeWithText("Row 1").performTouchInput { click() }
        frame()
        assertEquals(1, opened)
        frame(400)
        screen = Screen.SESSIONS
        frame(16)
        compose.onRoot().performTouchInput { swipeUp(durationMillis = 48) }
        frame(32)
        assertTrue(list.firstVisibleItemIndex > 0)
        assertTrue(detailAlive)
        frame(180)
        assertFalse(detailAlive)
        motion(0f)
        screen = Screen.CHAT
        frame(64)
        screen = Screen.SESSIONS
        frame(64)
        assertFalse(detailAlive)
    }

    @Test fun movedAndNewCardsCoverTheCardsThatSlide() {
        val first = listOf("a", "b", "c", "d")
        var rows by mutableStateOf(first)
        var filter by mutableStateOf(Filter())
        lateinit var moves: CardMoves
        show {
            // A light under the list, as the message canvas.
            Box(Modifier.fillMaxSize().background(Color.Red))
            moves = rememberCardMoves(rows.withIndex().associate { it.value to it.index }, filter, rememberReducedMotion())
            LazyColumn(Modifier.cardLayer(moves)) {
                items(rows, key = { it }) { id ->
                    // Each card has its white text in a column of its own, and no fill.
                    Box(cardMotion(moves, id).height(50.dp).fillMaxWidth().testTag(id)) {
                        Box(Modifier.offset(x = (id[0] - 'a').dp * 20).size(10.dp, 50.dp).background(Color.White))
                    }
                }
            }
        }
        fun tops() = rows.map { compose.onNodeWithTag(it).fetchSemanticsNode().boundsInRoot.top }
        fun rest() = rows.indices.map { it * 50f }
        assertTrue(moves.raised.isEmpty())

        rows = listOf("d", "a", "b", "c")
        frame()
        assertEquals(listOf(0f, 0f, 50f, 100f), tops())
        // The text of d shows at once. The text of a is under d and does not show, but the light does.
        assertEquals(Color.White, pixel(65, 25))
        assertEquals(Color.Red, pixel(5, 25))
        frame(96)
        val slide = tops()
        assertTrue("$slide", slide[0] == 0f && slide[1] > 0f && slide[1] < 50f)
        assertEquals(slide[1] + 50f, slide[2], 1f)
        assertEquals(Color.Red, pixel(5, 48))

        // During the slide, a new card shows at its place over a, which slides on from its place now.
        rows = listOf("d", "e", "a", "b", "c")
        frame()
        assertEquals(50f, tops()[1], 0f)
        assertEquals(Color.White, pixel(85, 75))
        assertTrue("${tops()}", tops()[2] < 60f)
        assertEquals(Color.Red, pixel(5, 75))
        frame(900)
        assertEquals(rest(), tops())
        assertTrue(moves.raised.isEmpty())

        // A removed card goes at once and the others close the gap.
        rows = rows - "d"
        frame(96)
        assertTrue("${tops()}", tops()[0] > 0f && tops()[0] < 50f)
        assertTrue(moves.raised.isEmpty())
        frame(500)

        // A filter change and animations off show the new order at once.
        filter = Filter(query = "a")
        rows = listOf("c", "a", "b")
        frame()
        assertEquals(rest(), tops())
        assertTrue(moves.raised.isEmpty())
        frame()
        motion(0f)
        frame(64)
        rows = listOf("new", "b", "c")
        frame()
        assertEquals(rest(), tops())
        assertTrue(moves.raised.isEmpty())
    }

    @Test fun newTextGlidesAtMostOneScreenAndEndsAtTheEnd() {
        val list = LazyListState()
        var count by mutableIntStateOf(8)
        var glide by mutableIntStateOf(0)
        show {
            LazyColumn(Modifier.fillMaxWidth().height(400.dp), state = list) {
                items(count) { Box(Modifier.fillMaxWidth().height(100.dp)) }
            }
            LaunchedEffect(glide) { if (glide > 0) glideToEnd(list) }
        }
        fun place() = list.firstVisibleItemIndex * 100 + list.firstVisibleItemScrollOffset
        glide++
        frame(300)
        frame()
        assertEquals(400, place())
        count = 10
        frame()
        glide++
        frame()
        assertEquals(400, place())
        frame(96)
        assertTrue("${place()}", place() in 401..599)
        frame(200)
        assertEquals(600, place())
        count = 50
        frame()
        glide++
        frame(96)
        frame()
        assertTrue("${place()}", place() in 4200..4599)
        frame(200)
        assertEquals(4600, place())
    }

    private val peers = listOf(Thread(id = "a", title = "Sketch"), Thread(id = "b", title = "Print")).associateBy { it.id }

    private fun textBounds() = compose.onAllNodes(SemanticsMatcher.keyIsDefined(SemanticsProperties.Text),
        useUnmergedTree = true).fetchSemanticsNodes().map { it.boundsInRoot }

    @Test fun liveReductionStopsPulseAndLightsBothEnds() {
        lateinit var step: () -> Int?
        val delivery = DeliveryMotion()
        delivery.lights.value = listOf(MessageFlight(Message("a", "b"), 0, 900.0, false))
        show {
            val reduced = rememberReducedMotion()
            step = rememberWorkingStep(reduced, true)
            LaunchedEffect(reduced) {
                if (reduced) delivery.stop(100, peers)
            }
        }
        frame(480)
        assertTrue(workingSignAlpha(step()) < 1f)
        motion(0f)
        frame(64)
        assertNull(step())
        assertTrue(delivery.lights.value.isEmpty())
        assertEquals("Sent a message to Print", delivery.roles("a")?.description)
        assertEquals("Got a message from Sketch", delivery.roles("b")?.description)
        assertEquals(mapOf("a" to 2100L, "b" to 2100L), delivery.highlights.value)
        motion(1f)
        frame(64)
        assertTrue(delivery.lights.value.isEmpty())
    }

    private val threaded = Thread(id = "a", title = "Sketch", projectName = "demo", state = "working", updatedAtMs = 1_000,
        multiAgentModeIsOn = true)

    @Composable
    private fun Card(row: Thread, comfortable: Boolean = true, offline: Boolean = false, step: () -> Int? = { null }) =
        SessionCard(row, comfortable, showBackground = true, drawerView = false, busy = false, opening = false, confirmed = false,
            nowMs = 60_000, messageLit = false, onMarkPlaced = {}, sendText = null, onChat = {}, onActions = {}, onCorner = {},
            onCardPlaced = {}, workingStep = step, modifier = Modifier.testTag("card"), offline = offline)

    private fun thread() = compose.onNodeWithTag("multi-agent-thread", useUnmergedTree = true)

    @Test fun multiAgentLineAndTextShowOnlyOnALiveWorkingRow() {
        var row by mutableStateOf(threaded)
        var comfortable by mutableStateOf(true)
        var offline by mutableStateOf(false)
        show { Card(row, comfortable, offline) }
        fun check(line: Boolean, text: Boolean) {
            frame()
            if (line) thread().assertExists() else thread().assertDoesNotExist()
            val said = compose.onAllNodesWithContentDescription("Multi-agent mode is on", substring = true)
            said.assertCountEquals(if (text) 1 else 0)
        }
        check(line = true, text = true)
        offline = true
        check(line = false, text = false)
        offline = false
        comfortable = false
        check(line = false, text = true)
        comfortable = true
        row = threaded.copy(state = "idle")
        check(line = false, text = false)
        row = threaded.copy(multiAgentModeIsOn = false)
        check(line = false, text = false)
    }

    @Test fun multiAgentLineEndsAtTheFooterAndDoesNotChangeTheCard() {
        var row by mutableStateOf(threaded)
        show { Card(row) }
        fun card() = compose.onNodeWithTag("card").fetchSemanticsNode().boundsInRoot
        val heights = listOf("Sketch", "Write the release notes for the next version and check each link in them two times").map { title ->
            row = threaded.copy(title = title, multiAgentModeIsOn = false)
            frame()
            val plain = card()
            row = threaded.copy(title = title)
            frame()
            assertEquals(plain, card())
            val line = thread().fetchSemanticsNode().boundsInRoot
            assertEquals(1f, line.width)
            assertEquals(8f + PROVIDER_MARK_SIZE / 2f, line.center.x, .5f)
            // The column is centered in the card: above the line are the icon and 4 dp, below it is half a footer line.
            assertEquals(PROVIDER_MARK_SIZE + 4f - CAPTION_LINE_HEIGHT / 2f, line.top - (card().bottom - line.bottom), .001f)
            line.height
        }
        assertEquals(TITLE_LINE_HEIGHT.toFloat(), heights[1] - heights[0], .001f)
    }

    @Test fun multiAgentLightMovesDownAndIsStillWithAnimationsOff() {
        var step by mutableStateOf<Int?>(null)
        show { Card(threaded, step = { step }) }
        fun column(): List<Color> {
            val map = thread().captureToImage().toPixelMap()
            return (0 until map.height).map { map[0, it] }
        }
        assertEquals(1, column().toSet().size)
        fun brightest(at: Int): Int {
            step = at
            frame()
            return column().map { it.green - (it.red + it.blue) / 2 }.let { greens -> greens.indexOf(greens.max()) }
        }
        val places = listOf(12, 20, 28).map(::brightest)
        assertTrue("$places", places[0] < places[1] && places[1] < places[2])
    }

    @Test fun marksAndPreviewLights() {
        motion(0f)
        show { Column { PetSettings("crab") {} } }
        val before = textBounds()
        compose.onNodeWithContentDescription("Crab").performClick()
        frame(96)
        val sample = compose.onNode(hasStateDescription("Write the release notes for 2.4 sent a message to Check the retry limits"))
        sample.assertExists()
        assertEquals(before, textBounds())
        frame(2100)
        sample.assertDoesNotExist()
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
    @Test fun withAnimationsOffEachChangeShowsAtOnce() {
        motion(0f)
        var changed by mutableStateOf(false)
        show {
            Column {
                OfflineBand(changed, rememberReducedMotion(), "2 min", true, {})
                if (changed) Box(Modifier.appearOnce().size(48.dp).background(Color.White))
                AnswerPanel()
                if (changed) {
                    val colors = activityColors()
                    val model = remember { SessionsViewModel(AsbApi(MemoryPaths(emptyList()), 1, "0".repeat(64)), "Sample") }
                    ApprovalCardPanel("sample", PhoneApproval("b".repeat(32), "tool", "Allow Bash?", emptyList()), false, false, model,
                        colors.text, colors.muted, colors.track, null, onDone = {})
                }
                MessageComposer(if (changed) Composer(draft = "one\ntwo\nthree", status = ComposerStatus.Sending) else Composer(), false,
                    TextFieldValue(if (changed) "one\ntwo\nthree" else ""), Mention(), 6000, {}, {}, {})
                ActivityLoading()
            }
        }
        changed = true
        draft.value = draft.value.choose(question, 0, "PNG")
        // An animation of no length ends in the second frame.
        repeat(2) { frame() }
        fun shown() = compose.onRoot().captureToImage().asAndroidBitmap()
        val first = shown()
        compose.onNodeWithText("Loading").assertIsDisplayed()
        // The Allow button is still in its wait of one second.
        for (ms in listOf(96L, 400L)) {
            frame(ms)
            assertTrue("after $ms ms", first.sameAs(shown()))
        }
    }
}
