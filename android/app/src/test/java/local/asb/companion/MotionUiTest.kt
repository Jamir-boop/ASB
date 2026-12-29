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
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.*
import androidx.compose.runtime.snapshots.Snapshot
import androidx.compose.ui.*
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.graphics.toPixelMap
import androidx.compose.ui.hapticfeedback.HapticFeedback
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback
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
        frame(48)
        assertEquals(bottom + 2f, height, 0f)
        val background = pixel(30, bottom)
        assertTrue(background.red > .5f && background.green < .5f)
        frame(112)
        assertNotEquals(background, pixel(30, bottom))
        motion(0f)
        frame(64)
        compose.onNodeWithText("Last line").assertDoesNotExist()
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

    @Test fun deliveriesKeepTextStillAndDescribeBothCardsWithoutLiveRegions() {
        motion(0f)
        val delivery = DeliveryMotion()
        show {
            Column {
                for ((id, row) in peers) {
                    SessionCard(row.copy(projectName = "Project", inTerminal = id == "b"), id == "a", true, false, false, false, false, 100,
                        delivery.roles(id) != null, {}, true, {}, {}, {}, {}, { 1f }, Modifier.testTag(id),
                        roles = delivery.roles(id))
                }
            }
        }
        val initial = textBounds()
        compose.onNodeWithText("Sketch", useUnmergedTree = true).assertExists()
        compose.onNodeWithText("Project", useUnmergedTree = true).assertExists()
        // Compact clears text semantics. Compare all pixels after the provider slot instead.
        fun compactText() = compose.onNodeWithTag("b").captureToImage().asAndroidBitmap().let {
            android.graphics.Bitmap.createBitmap(it, 24, 0, it.width - 24, it.height)
        }
        val compact = compactText()
        delivery.show(Message("a", "b"), 100, peers)
        frame()
        assertEquals(initial, textBounds())
        assertTrue(compact.sameAs(compactText()))
        delivery.show(Message("b", "a"), 200, peers)
        frame()
        assertEquals(initial, textBounds())
        assertTrue(compact.sameAs(compactText()))
        compose.onNode(hasStateDescription("Sent a message to Print. Got a message from Print")).assertExists()
        compose.onNode(hasStateDescription("Sent a message to Sketch. Got a message from Sketch")).assertExists()
        compose.onAllNodes(SemanticsMatcher.keyIsDefined(SemanticsProperties.LiveRegion), true).assertCountEquals(0)
    }

    @Test fun cornerCircleShowsThePressAndIsDimWhileTheRowIsBusy() {
        var busy by mutableStateOf(false)
        var tapped = ""
        show {
            Box(Modifier.background(MaterialTheme.colorScheme.background)) {
                SessionCard(Thread(id = "a", title = "Sketch", pinned = true), true, true, false, busy, false, false, 100,
                    false, {}, true, {}, {}, { tapped = it }, {}, { 1f })
            }
        }
        val circle = compose.onNodeWithTag("corner-circle", useUnmergedTree = true)
        // A place in the circle beside the glyph.
        fun shade() = circle.captureToImage().toPixelMap().let { it[it.width / 2, 2].luminance() }
        val rest = shade()
        val corner = compose.onNodeWithContentDescription("Unpin in ASB", substring = true, useUnmergedTree = true)
        corner.performTouchInput { down(center) }
        frame(120)
        assertTrue("$rest ${shade()}", shade() > rest)
        corner.performTouchInput { up() }
        frame(120)
        assertEquals("unpin", tapped)
        assertEquals(rest, shade(), .001f)
        busy = true
        frame()
        assertTrue("$rest ${shade()}", shade() < rest)
    }

    @Test fun liveReductionStopsPulseAndLightsBothEnds() {
        lateinit var alpha: () -> Float
        val delivery = DeliveryMotion()
        delivery.lights.value = listOf(MessageFlight(Message("a", "b"), 0, 900.0, false))
        show {
            val reduced = rememberReducedMotion()
            alpha = rememberWorkingAlpha(reduced, true)
            LaunchedEffect(reduced) {
                if (reduced) delivery.stop(100, peers)
            }
        }
        frame(480)
        assertTrue(alpha() < 1f)
        motion(0f)
        frame(64)
        assertEquals(1f, alpha())
        assertTrue(delivery.lights.value.isEmpty())
        assertEquals("Sent a message to Print", delivery.roles("a")?.description)
        assertEquals("Got a message from Sketch", delivery.roles("b")?.description)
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
        show {
            Column {
                OfflineBand(visible, rememberReducedMotion(), "2 min", true, {})
                Text("Below")
            }
        }
        visible = true
        frame()
        fun height() = compose.onNodeWithText("Below").fetchSemanticsNode().boundsInRoot.top
        val firstHeight = height()
        frame(200)
        assertEquals(firstHeight, height(), 0f)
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
        val disabledImage = send.captureToImage().toPixelMap()
        val disabled = fill()
        draft.value = draft.value.choose(question, 0, "PNG")
        frame()
        send.assertIsEnabled()
        frame(76)
        val middleImage = send.captureToImage().toPixelMap()
        val middle = fill()
        frame(160)
        val enabled = fill()
        val enabledImage = send.captureToImage().toPixelMap()
        val y = enabledImage.height / 2
        val x = (enabledImage.width / 2 - 15..enabledImage.width / 2 + 15).minBy { enabledImage[it, y].blue }
        val labels = listOf(disabledImage, middleImage, enabledImage).map { it[x, y].red }
        assertTrue("Send label: $labels", labels[0] > labels[1] && labels[1] > labels[2])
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
        assertEquals(enabledImage[x, y], send.captureToImage().toPixelMap()[x, y])
    }

    @Test fun approvalWaitFillsALineEasesTheButtonsAndEachTapVibrates() {
        val vibrations = mutableListOf<HapticFeedbackType>()
        val haptic = object : HapticFeedback {
            override fun performHapticFeedback(hapticFeedbackType: HapticFeedbackType) { vibrations += hapticFeedbackType }
        }
        var request by mutableStateOf("a".repeat(32))
        var muted = Color.Transparent
        show {
            val colors = activityColors()
            muted = colors.muted
            val model = remember { SessionsViewModel(AsbApi(MemoryPaths(emptyList()), 1, "0".repeat(64)), "Sample") }
            CompositionLocalProvider(LocalHapticFeedback provides haptic) {
                ApprovalCardPanel("sample", PhoneApproval(request, "tool", "Allow Bash?", listOf(ApprovalItem("Command", "echo made-up"))),
                    false, false, model, colors.text, colors.muted, colors.track, null, onDone = {})
            }
        }
        val deny = compose.onNodeWithText("Deny")
        val allow = compose.onNodeWithText("Allow once")
        fun line(part: Float): Color {
            val left = deny.fetchSemanticsNode().boundsInRoot
            val right = allow.fetchSemanticsNode().boundsInRoot
            return pixel((left.left + (right.right - left.left) * part).toInt(), left.top.toInt() - 4)
        }
        fun fill() = allow.captureToImage().toPixelMap()[16, 8]
        val empty = line(.9f)
        val waiting = fill()
        frame(500)
        frame()
        deny.assertIsNotEnabled()
        allow.assertIsNotEnabled()
        assertEquals(muted, line(.2f))
        assertEquals(empty, line(.9f))
        frame(500)
        frame()
        deny.assertIsEnabled()
        assertEquals(empty, line(.2f))
        frame(48)
        val middle = fill()
        frame(160)
        assertTrue("$waiting $middle ${fill()}", middle.blue > waiting.blue && middle.blue < fill().blue)
        allow.performClick()
        assertEquals(listOf(HapticFeedbackType.Confirm), vibrations)
        motion(0f)
        request = "b".repeat(32)
        frame()
        frame(500)
        frame()
        deny.assertIsNotEnabled()
        assertEquals(empty, line(.2f))
        frame(600)
        frame()
        deny.performClick()
        assertEquals(listOf(HapticFeedbackType.Confirm, HapticFeedbackType.Reject), vibrations)
    }

    @Test fun composerSendColorsMoveTogether() {
        var draft by mutableStateOf(Composer())
        show { MessageComposer(draft, false, TextFieldValue(draft.draft), Mention(), 6000, {}, {}, {}) }
        val send = compose.onNodeWithContentDescription("Send")
        fun colors(): Pair<Color, Color> {
            val image = send.captureToImage().toPixelMap()
            return image[8, 24] to image[24, 24]
        }
        val disabled = colors()
        draft = Composer(draft = "Send this")
        frame()
        send.assertIsEnabled()
        frame(76)
        val middle = colors()
        frame(160)
        val enabled = colors()
        assertTrue("$disabled $middle $enabled", middle.first.blue > disabled.first.blue && middle.first.blue < enabled.first.blue)
        assertTrue("$disabled $middle $enabled", middle.second.red < disabled.second.red && middle.second.red > enabled.second.red)
        motion(0f)
        frame(64)
        draft = Composer()
        frame()
        assertEquals(disabled, colors())
    }

    @Test fun attachmentSnapsButDraftGrows() {
        var draft by mutableStateOf(Composer())
        show {
            Box(Modifier.testTag("composer")) {
                MessageComposer(draft, false, TextFieldValue(draft.draft), Mention(), 6000, {}, {}, {}, attach = true)
            }
        }
        fun height() = compose.onNodeWithTag("composer").fetchSemanticsNode().size.height
        val initial = height()
        draft = Composer(attachments = listOf(PickedAttachment("one", "map.png", 1024, { null })))
        frame()
        val attached = height()
        assertTrue(attached > initial)
        frame(240)
        assertEquals(attached, height())
        draft = Composer()
        frame()
        assertEquals(initial, height())
        frame()
        draft = Composer(draft = "one\ntwo\nthree\nfour")
        frame(96)
        val middle = height()
        frame(200)
        assertTrue("$initial $middle ${height()}", middle > initial && middle < height())
        motion(0f)
        frame(64)
        draft = Composer()
        frame()
        assertEquals(initial, height())
    }

    @Test fun jumpFadesWithoutScalingAndLoadingIsStaticWhenReduced() {
        var visible by mutableStateOf(false)
        show {
            Column {
                JumpToLatestArrow(visible, false, activityColors(), {}, Modifier)
                ActivityLoading()
            }
        }
        val arrow = compose.onNodeWithContentDescription(jumpToLatestLabel(false))
        val spinner = compose.onNode(hasProgressBarRangeInfo(ProgressBarRangeInfo.Indeterminate))
        spinner.assertExists()
        visible = true
        frame(64)
        val bounds = arrow.fetchSemanticsNode().boundsInRoot
        frame(200)
        assertEquals(bounds, arrow.fetchSemanticsNode().boundsInRoot)
        visible = false
        frame(48)
        arrow.assertExists()
        frame(96)
        arrow.assertDoesNotExist()
        motion(0f)
        frame(64)
        spinner.assertDoesNotExist()
        compose.onNodeWithText("Loading").assert(hasStateDescription("Loading"))
        visible = true
        frame(48)
        assertEquals(bounds, arrow.fetchSemanticsNode().boundsInRoot)
    }

    @Test fun newReplyJumpIsOpaqueOnFirstFrame() {
        var visible by mutableStateOf(false)
        var accent = Color.Transparent
        show {
            val colors = activityColors()
            accent = colors.accent
            JumpToLatestArrow(visible, true, colors, {}, Modifier)
        }
        visible = true
        frame()
        val bounds = compose.onNodeWithContentDescription(jumpToLatestLabel(true)).fetchSemanticsNode().boundsInRoot
        assertEquals(accent, pixel(bounds.right.toInt() - 7, bounds.top.toInt() + 7))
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
        compose.onNode(sending).assertDoesNotExist()
        compose.onNodeWithText(MESSAGE_SENDING).assertIsDisplayed()
        motion(1f)
        frame(64)
        compose.onNode(sending).assertExists()
    }
}
