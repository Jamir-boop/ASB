package local.asb.companion

import android.app.Application
import android.os.Looper
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.graphics.toPixelMap
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.*
import androidx.compose.ui.test.junit4.StateRestorationTester
import androidx.compose.ui.test.junit4.createComposeRule
import java.util.Collections
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonPrimitive
import local.asb.companion.data.*
import local.asb.companion.data.Thread
import local.asb.companion.net.AsbApi
import local.asb.companion.net.MemoryEngines
import local.asb.companion.net.MemoryPaths
import local.asb.companion.ui.*
import okhttp3.mockwebserver.*
import org.junit.*
import org.junit.Assert.*
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/** What stays of a chat while its screen is closed: the draft, its send, and the last turns ([ChatMemory]). */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [36], application = Application::class, qualifiers = "w393dp-h873dp")
class ChatMemoryUiTest {
    @OptIn(ExperimentalTestApi::class)
    @get:Rule val compose = createComposeRule(effectContext = StandardTestDispatcher())

    private lateinit var tls: TlsTestServer
    private lateinit var api: AsbApi
    private lateinit var model: SessionsViewModel
    private val messages = Collections.synchronizedList(mutableListOf<JsonObject>())
    @Volatile private var messageReply: () -> MockResponse = { MockResponse().setBody("""{"sent":true}""") }
    @Volatile private var chatReply: (RecordedRequest) -> MockResponse = { MockResponse().setBody("""{"turns":[],"more":false}""") }
    private val open = mutableStateOf<String?>("local_1")

    private var question: PhoneQuestion? = null

    // The requests for the chat with the name of the server that got them.
    private val requests = Collections.synchronizedList(mutableListOf<String>())
    @Volatile private var uploadGate = CountDownLatch(0)
    private var other: TlsTestServer? = null

    private fun server(name: String) = TlsTestServer.start("ASB chat memory test") {
        dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val path = request.requestUrl!!.encodedPath
                requests += "$name ${path.substringAfterLast('/')}"
                return when {
                    path.endsWith("/hello") -> MockResponse().setBody("""{"api":1,"deviceId":"0123456789ab","sendText":true}""")
                    path.endsWith("/chat") -> chatReply(request)
                    path.endsWith("/files") -> {
                        if (name == "paired") uploadGate.await(20, TimeUnit.SECONDS)
                        MockResponse().setBody("""{"fileId":"${(if (name == "paired") "a" else "b").repeat(32)}","name":"photo.png","size":10}""")
                    }
                    path.endsWith("/message") -> {
                        messages += AsbJson.parseToJsonElement(request.body.readUtf8()) as JsonObject
                        messageReply()
                    }
                    else -> MockResponse().setResponseCode(404)
                }
            }
        }
    }

    @Before fun start() {
        tls = server("paired")
        api = tls.api()
        model = SessionsViewModel(api, "Test PC")
    }

    @After fun stop() {
        tls.shutdown()
        other?.shutdown()
    }

    /** The open chat of a third machine, first on the paired PC. The result changes its engine to another one of the group. */
    private fun showOnTwoEngines(): () -> Unit {
        val peer = server("other").also { other = it }
        val local = listOf(Endpoint("lan", "127.0.0.1"))
        val second = Engine(peer.fingerprint.take(16), "Other PC", peer.port, peer.fingerprint, local)
        api = AsbApi(MemoryPaths(local), tls.port, tls.fingerprint, "t".repeat(43), MemoryEngines(listOf(second)))
        val row = Thread(id = "m:third:one", provider = "claude-desktop-code", canMessage = true, remote = true)
        val engine = mutableStateOf("")
        compose.setContent {
            ChatLayers(row.id) { ChatScreen(api, engine.value, it, row, listOf(row), onBack = {}, requestModel = model) }
        }
        return {
            engine.value = second.machineId
            waitFor { "other chat" in requests }
        }
    }
    private val photo = PickedAttachment("k1", "photo.png", 10L, readBytes = { ByteArray(10) })
    private fun sent(name: String) = messages.map { it[name]!!.jsonPrimitive.content }

    @androidx.compose.runtime.Composable private fun OpenChat() {
        open.value?.let { id ->
            val row = Thread(id = id, provider = "claude-desktop-code", title = "Made-up chat", canMessage = true, question = question)
            ChatScreen(api, "", id, row, listOf(row), onBack = {}, requestModel = model)
        }
    }

    private fun waitFor(condition: () -> Boolean) = compose.waitUntil(20_000) {
        Shadows.shadowOf(Looper.getMainLooper()).idle()
        condition()
    }
    private fun shown(text: String) = compose.onAllNodesWithText(text).fetchSemanticsNodes().isNotEmpty()
    private val field get() = compose.onNode(hasSetTextAction())
    private fun waitForField(text: String) = waitFor { field.fetchSemanticsNode().config[SemanticsProperties.EditableText].text == text }
    private fun send(label: String = "Send") = compose.onNodeWithContentDescription(label).performClick()
    private fun reopen(id: String?) {
        open.value = id
        compose.waitForIdle()
    }

    @Test fun aDraftStaysForItsRowOverBackAndRotation() {
        val rotation = StateRestorationTester(compose)
        rotation.setContent { OpenChat() }
        field.performTextInput("Half a message")
        rotation.emulateSavedInstanceStateRestore()
        waitForField("Half a message")
        reopen(null)
        reopen("local_2")
        waitForField("")
        reopen("local_1")
        waitForField("Half a message")
        send()
        waitFor { shown(MESSAGE_SENT) }
        reopen(null)
        reopen("local_1")
        waitForField("")
        assertFalse(shown(MESSAGE_SENT))
    }

    @Test fun aTextStaysInTheFieldWithTheKeyboardWhenTheEngineChanges() {
        chatReply = { MockResponse().setBody(turns(1..30)) }
        val changeEngine = showOnTwoEngines()
        waitFor { shown("Made-up reply 30") }
        field.performTextInput("Half a message")
        field.assertIsFocused()
        changeEngine()
        waitFor { shown("Made-up reply 30") }
        waitForField("Half a message")
        field.assertIsFocused()
        // The composer still has its place below the last turn.
        val end = compose.onNodeWithText("Made-up reply 30").fetchSemanticsNode().boundsInRoot.bottom
        assertTrue(end <= field.fetchSemanticsNode().boundsInRoot.top)
    }

    @Test fun aSendThatFailsAfterAnEngineChangeShowsRetryWhichGoesToTheNewEngineWithTheSameId() {
        val gate = CountDownLatch(1)
        messageReply = {
            gate.await(20, TimeUnit.SECONDS)
            MockResponse().setResponseCode(500).setBody("{}")
        }
        val changeEngine = showOnTwoEngines()
        waitFor { "paired chat" in requests }
        field.performTextInput("Send me once")
        model.chats.draft("m:third:one").attach(api, "", listOf(photo), System::currentTimeMillis)
        waitFor { model.chats.draft("m:third:one").composer.attachments.single().uploadedId != null }
        send()
        waitFor { messages.size == 1 }
        changeEngine()
        assertTrue(shown("Send me once"))
        gate.countDown()
        waitFor { shown(MESSAGE_FAILED) }
        waitForField("Send me once")
        messageReply = { MockResponse().setBody("""{"sent":true}""") }
        send("Retry")
        waitFor { shown(MESSAGE_SENT) }
        assertEquals(listOf("paired files", "paired message", "other files", "other message"),
            requests.filter { it.endsWith("files") || it.endsWith("message") })
        assertEquals(1, sent("messageId").distinct().size)
        // Each engine knows only the file that it took.
        assertEquals(listOf("a", "b").map { it.repeat(32) }, messages.map { (it["files"] as JsonArray).single().jsonPrimitive.content })
    }

    @Test fun aSendDoesNotWaitForAnUploadToTheEngineBefore() {
        uploadGate = CountDownLatch(1)
        val changeEngine = showOnTwoEngines()
        model.chats.draft("m:third:one").attach(api, "", listOf(photo), System::currentTimeMillis)
        waitFor { "paired files" in requests }
        changeEngine()
        try {
            send()
            waitFor { messages.size == 1 }
        } finally {
            uploadGate.countDown()
        }
        assertEquals("other message", requests.last { it.endsWith("message") })
        assertEquals("b".repeat(32), (messages.single()["files"] as JsonArray).single().jsonPrimitive.content)
    }

    @Test fun aSendThatFailsWhileTheChatIsClosedComesBackWithRetryAndTheSameId() {
        val gate = CountDownLatch(1)
        messageReply = {
            gate.await(20, TimeUnit.SECONDS)
            MockResponse().setResponseCode(500).setBody("{}")
        }
        compose.setContent { OpenChat() }
        field.performTextInput("Send me once")
        send()
        waitFor { messages.size == 1 }
        reopen(null)
        gate.countDown()
        waitFor { model.chats.draft("local_1").composer.status == ComposerStatus.Failed }
        messageReply = { MockResponse().setBody("""{"sent":true}""") }
        reopen("local_1")
        waitForField("Send me once")
        send("Retry")
        waitFor { shown(MESSAGE_SENT) }
        assertEquals(2, messages.size)
        assertEquals(messages[0]["messageId"]!!.jsonPrimitive.content, messages[1]["messageId"]!!.jsonPrimitive.content)
    }

    @Test fun aSendThatEndsWhileTheChatIsClosedLeavesNoTurnAndNoStatus() {
        val gate = CountDownLatch(1)
        messageReply = {
            gate.await(20, TimeUnit.SECONDS)
            MockResponse().setBody("""{"sent":true}""")
        }
        compose.setContent { OpenChat() }
        field.performTextInput("Sent long ago")
        send()
        waitFor { messages.size == 1 }
        val draft = model.chats.draft("local_1")
        reopen(null)
        assertEquals(1, draft.pending.size)
        gate.countDown()
        waitFor { !draft.sends }
        assertTrue(draft.pending.isEmpty())
        assertNotSame(draft, model.chats.draft("local_1"))
        // The newest turns no longer have the message.
        chatReply = { MockResponse().setBody(turns(1..30)) }
        reopen("local_1")
        waitFor { shown("Made-up reply 30") }
        assertFalse(shown("Sent long ago"))
        assertFalse(shown(MESSAGE_SENT))
    }

    @Test fun aRefusedMessageAndANewTextBothStayAndRetryKeepsTheMessageId() {
        val gate = CountDownLatch(1)
        messageReply = {
            gate.await(20, TimeUnit.SECONDS)
            MockResponse().setResponseCode(429).setBody("""{"error":"Too many messages. Try again in a minute."}""")
        }
        compose.setContent { OpenChat() }
        field.performTextInput("First text")
        send()
        waitFor { messages.size == 1 }
        waitForField("")
        field.performTextInput("Second text")
        gate.countDown()
        waitFor { shown("Too many messages. Try again in a minute.") }
        waitForField("Second text")
        assertTrue(shown("First text"))
        messageReply = { MockResponse().setBody("""{"sent":true}""") }
        send("Retry the earlier message")
        waitFor { shown(MESSAGE_SENT) }
        waitForField("Second text")
        send()
        waitFor { messages.size == 3 }
        assertEquals(listOf("First text", "First text", "Second text"), messages.map { it["text"]!!.jsonPrimitive.content })
        val ids = messages.map { it["messageId"]!!.jsonPrimitive.content }
        assertEquals(ids[0], ids[1])
        assertNotEquals(ids[1], ids[2])
        compose.onNodeWithContentDescription("Retry the earlier message").assertDoesNotExist()
    }

    private fun turns(range: IntRange, end: String = """"more":false""") = range.joinToString(",", """{"turns":[""", "],$end}") {
        """{"role":"assistant","text":"Made-up reply $it","atMs":$it,"cut":false}"""
    }
    private val list get() = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex))

    @Test fun aChatOpensAgainWithItsLastTurnsAndTheFirstReplyDoesNotPullAReaderToTheEnd() {
        val tags = Collections.synchronizedList(mutableListOf<String?>())
        var gate = CountDownLatch(0)
        chatReply = { request ->
            tags += request.getHeader("If-None-Match")
            gate.await(20, TimeUnit.SECONDS)
            if (request.getHeader("If-None-Match") == "\"made-up\"") MockResponse().setResponseCode(304)
            else MockResponse().setBody(turns(1..30)).setHeader("ETag", "\"made-up\"")
        }
        val rotation = StateRestorationTester(compose)
        rotation.setContent { OpenChat() }
        waitFor { shown("Made-up reply 30") }
        reopen(null)
        gate = CountDownLatch(1)
        reopen("local_1")
        // The PC has not answered yet.
        waitFor { shown("Made-up reply 30") }
        list.performScrollToIndex(0)
        waitFor { shown("Made-up reply 1") }
        gate.countDown()
        val reads = tags.size
        waitFor { tags.size >= reads + 2 }
        assertEquals(listOf(null, "\"made-up\""), tags.take(2))
        assertTrue(shown("Made-up reply 1"))
        rotation.emulateSavedInstanceStateRestore()
        waitFor { shown("Made-up reply 1") }
        assertFalse(shown("Made-up reply 30"))
        list.performScrollToIndex(29)
        waitFor { shown("Made-up reply 30") }
        rotation.emulateSavedInstanceStateRestore()
        waitFor { shown("Made-up reply 30") }
    }

    @Test fun aChatFromTheMemoryStaysAtItsRequestWhenTheFirstReadBringsNewTurns() {
        chatReply = { MockResponse().setBody(turns(1..30)) }
        compose.setContent { OpenChat() }
        waitFor { shown("Made-up reply 30") }
        reopen(null)
        question = PhoneQuestion("a".repeat(32), listOf(QuestionItem("Proceed?", "", listOf(QuestionOption("Yes")))))
        val gate = CountDownLatch(1)
        chatReply = {
            gate.await(20, TimeUnit.SECONDS)
            MockResponse().setBody(turns(21..50))
        }
        reopen("local_1")
        waitFor { shown("Made-up reply 30") && shown("Proceed?") }
        gate.countDown()
        waitFor { shown("Made-up reply 50") && compose.onNodeWithText("Proceed?").isDisplayed() }
    }

    // The scroll to the end at the opening can come after the text.
    private fun scrollUpTo(text: String) = waitFor {
        list.performScrollToIndex(0)
        shown(text)
    }

    /** Loads the second older page of a chat while a poll brings [polled]. */
    private fun loadASecondOlderPageDuringAPollOf(polled: IntRange) {
        val gate = CountDownLatch(1)
        fun older(cursor: String) = """"more":true,"older":"$cursor""""
        var newest = 61..90
        chatReply = {
            MockResponse().setBody(when (it.requestUrl!!.queryParameter("before")) {
                "first" -> turns(31..60, older("second"))
                "second" -> {
                    gate.await(20, TimeUnit.SECONDS)
                    turns(1..30)
                }
                else -> turns(newest, older("first"))
            })
        }
        compose.setContent { OpenChat() }
        waitFor { shown("Made-up reply 90") }
        fun lastRead() = model.chats.lastRead("", "local_1")!!
        scrollUpTo("Show older turns")
        compose.onNodeWithText("Show older turns").performClick()
        waitFor { lastRead().history.older == "second" }
        scrollUpTo("Show older turns")
        compose.onNodeWithText("Show older turns").performClick()
        try {
            newest = polled
            waitFor { lastRead().state.reply!!.turns.last().atMs == polled.last.toLong() }
            scrollUpTo("Loading...")
        } finally {
            gate.countDown()
        }
        waitFor { !shown("Loading...") }
    }
    private fun keptTurns() = model.chats.lastRead("", "local_1")!!.let { it.history.shown(it.state.reply!!).turns.map { turn -> turn.atMs.toInt() } }

    @Test fun aTurnThatAPollMovesWhileAnOlderPageLoadsShowsOnce() {
        loadASecondOlderPageDuringAPollOf(62..91)
        assertEquals((1..91).toList(), keptTurns())
        list.performScrollToIndex(60)
        waitFor { shown("Made-up reply 61") }
        compose.onAllNodesWithText("Made-up reply 61").assertCountEquals(1)
    }

    @Test fun anOlderPageDoesNotComeBackWhenAPollDroppedTheTurnsAfterIt() {
        loadASecondOlderPageDuringAPollOf(151..180)
        assertEquals((151..180).toList(), keptTurns())
        scrollUpTo("Show older turns")
        assertTrue(shown("Made-up reply 151"))
    }

    @Test fun aChatFromTheMemoryDropsItsOlderPageWhenTurnsAreMissingAfterIt() {
        val more = """"more":true,"older":"made-up""""
        chatReply = { MockResponse().setBody(if (it.requestUrl!!.queryParameter("before") == null) turns(31..60, more) else turns(1..30)) }
        compose.setContent { OpenChat() }
        waitFor { shown("Made-up reply 60") }
        scrollUpTo("Show older turns")
        compose.onNodeWithText("Show older turns").performClick()
        waitFor { model.chats.lastRead("", "local_1")!!.history.prefix.size == 30 }
        reopen(null)
        chatReply = { MockResponse().setBody(turns(91..120, more)) }
        reopen("local_1")
        waitFor { shown("Made-up reply 120") }
        scrollUpTo("Show older turns")
        assertTrue(shown("Made-up reply 91"))
    }

    @Test fun aRetryThatThePcCanNoLongerRecognizeSaysSoBeforeItGoesOut() {
        var nowMs = 1_000_000L
        val row = Thread(id = "agy:made-up", provider = "antigravity", canMessage = true)
        messageReply = { MockResponse().setResponseCode(500).setBody("{}") }
        compose.setContent {
            if (open.value != null) ChatScreen(api, "", row.id, row, listOf(row), onBack = {}, clock = { nowMs }, requestModel = model)
        }
        field.performTextInput("Send me once")
        send()
        waitFor { shown(MESSAGE_FAILED) }
        // The chat stays open: the note still has the old promise at the tap, so the tap only corrects it.
        nowMs += MESSAGE_ID_KNOWN_MS
        send("Retry")
        waitFor { shown(MESSAGE_FAILED_OLD) }
        assertEquals(1, messages.size)
        send("Retry")
        waitFor { messages.size == 2 && shown(MESSAGE_FAILED_OLD) }
        messageReply = { MockResponse().setBody("""{"sent":true}""") }
        send("Retry")
        waitFor { shown(MESSAGE_SENT_AT_PROMPT) }
        assertEquals(1, messages.map { it["messageId"] }.distinct().size)
        // A chat that opens again shows the right note at once.
        messageReply = { MockResponse().setResponseCode(500).setBody("{}") }
        field.performTextInput("Another message")
        send()
        waitFor { shown(MESSAGE_FAILED) }
        reopen(null)
        nowMs += MESSAGE_ID_KNOWN_MS
        reopen("a")
        waitFor { shown(MESSAGE_FAILED_OLD) }
        assertEquals(4, messages.size)
    }

    @Test fun aTextWithNoTurnOnTheScreenStaysInTheFieldUntilThePcAnswers() {
        val noChat = "No chat for this session."
        for ((id, error, notice) in listOf(Triple("local_1", noChat, CHAT_NONE), Triple("local_2", "Route is not available.", CHAT_OFF))) {
            val gate = CountDownLatch(1)
            messageReply = {
                gate.await(20, TimeUnit.SECONDS)
                MockResponse().setBody("""{"sent":true}""")
            }
            chatReply = { MockResponse().setResponseCode(404).setBody("""{"error":"$error"}""") }
            if (error == noChat) compose.setContent { OpenChat() } else reopen(id)
            waitFor { shown(notice) }
            field.performTextInput("Words for $id")
            val sentBefore = messages.size
            send()
            waitFor { messages.size == sentBefore + 1 && shown(MESSAGE_SENDING) }
            waitForField("Words for $id")
            gate.countDown()
            waitFor { shown(MESSAGE_SENT) }
            waitForField("")
        }
    }

    @Test fun aNotificationTapOnTheOpenChatGoesToItsRequest() {
        chatReply = { MockResponse().setBody(turns(1..30)) }
        val tapMs = mutableStateOf(0L)
        val question = PhoneQuestion("a".repeat(32), listOf(QuestionItem("Proceed?", "", listOf(QuestionOption("Yes")))))
        val row = Thread(id = "local_1", provider = "claude-desktop-code", question = question)
        compose.setContent {
            ChatScreen(api, "", row.id, row, listOf(row), onBack = {}, requestModel = model, requestTapMs = tapMs.value)
        }
        waitFor { shown("Made-up reply 30") && shown("Proceed?") }
        list.performScrollToIndex(0)
        waitFor { shown("Made-up reply 1") && !shown("Proceed?") }
        tapMs.value = 1
        waitFor { shown("Proceed?") }
    }

    @Test fun aRequestThatArrivesDuringTheScrollIsFollowedAndAFingerDoesNotEndThePoll() {
        var last = 30
        val reads = AtomicInteger()
        chatReply = {
            reads.incrementAndGet()
            MockResponse().setBody(turns(1..last))
        }
        val question = PhoneQuestion("a".repeat(32), listOf(QuestionItem("Proceed?", "", listOf(QuestionOption("Yes")))))
        val row = mutableStateOf(Thread(id = "local_1", provider = "claude-desktop-code"))
        compose.setContent { ChatScreen(api, "", "local_1", row.value, listOf(row.value), onBack = {}, requestModel = model) }
        waitFor { shown("Made-up reply 30") }
        fun atEnd() = list.fetchSemanticsNode().config[SemanticsProperties.VerticalScrollAxisRange].let { it.value() >= it.maxValue() }
        fun waitForGlide(text: String) {
            compose.mainClock.autoAdvance = false
            val before = reads.get()
            waitFor {
                // The next read is up to 5 s away; after it, each frame counts.
                if (reads.get() == before) compose.mainClock.advanceTimeBy(500) else compose.mainClock.advanceTimeByFrame()
                shown(text) && !atEnd()
            }
            // Past the two frames of the layout.
            repeat(4) { compose.mainClock.advanceTimeByFrame() }
            assertFalse(atEnd())
        }
        last = 31
        waitForGlide("Made-up reply 31")
        list.performTouchInput { down(center); moveBy(androidx.compose.ui.geometry.Offset(0f, 200f)); up() }
        compose.mainClock.autoAdvance = true
        waitFor { compose.onAllNodesWithContentDescription("Jump to latest").fetchSemanticsNodes().isNotEmpty() }
        last = 32
        // The poll still runs: the dot of a new reply shows.
        waitFor { compose.onAllNodesWithContentDescription(JUMP_TO_LATEST_NEW_REPLY).fetchSemanticsNodes().isNotEmpty() }
        compose.onNodeWithContentDescription(JUMP_TO_LATEST_NEW_REPLY).performClick()
        waitFor { shown("Made-up reply 32") && atEnd() }
        last = 33
        waitForGlide("Made-up reply 33")
        row.value = row.value.copy(question = question)
        // The card is there at once: the scroll of the text does not go on under it.
        repeat(5) {
            Shadows.shadowOf(Looper.getMainLooper()).idle()
            compose.mainClock.advanceTimeByFrame()
        }
        assertTrue(shown("Proceed?") && atEnd())
        compose.mainClock.autoAdvance = true
        waitFor { shown("Proceed?") }
        compose.onNodeWithText("Proceed?").assertIsDisplayed()
    }

    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    @Test fun theFirstTextFadesInAfterALoadingSignAndARequestCardDoesNot() {
        val gate = CountDownLatch(1)
        chatReply = {
            gate.await(20, TimeUnit.SECONDS)
            MockResponse().setBody(turns(1..2))
        }
        val question = PhoneQuestion("a".repeat(32), listOf(QuestionItem("Proceed?", "", listOf(QuestionOption("Yes")))))
        val row = mutableStateOf(Thread(id = "local_1", provider = "claude-desktop-code"))
        compose.setContent { AsbTheme(Palette()) {
            ChatScreen(api, "", "local_1", row.value, listOf(row.value), onBack = {}, requestModel = model)
        } }
        val loading = hasProgressBarRangeInfo(androidx.compose.ui.semantics.ProgressBarRangeInfo.Indeterminate)
        fun loads() = compose.onAllNodes(loading).fetchSemanticsNodes().isNotEmpty()
        assertFalse(loads())
        waitFor { loads() }
        row.value = row.value.copy(question = question)
        waitFor { shown("Proceed?") }
        assertFalse(loads())
        fun light(text: String) = compose.onNodeWithText(text).captureToImage().toPixelMap().let { map ->
            (0 until map.width).maxOf { x -> (0 until map.height).maxOf { y -> map[x, y].green } }
        }
        val card = light("Proceed?")
        compose.mainClock.autoAdvance = false
        gate.countDown()
        waitFor {
            compose.mainClock.advanceTimeByFrame()
            shown("Made-up reply 2")
        }
        repeat(3) { compose.mainClock.advanceTimeByFrame() }
        val early = light("Made-up reply 2")
        assertEquals(card, light("Proceed?"), .01f)
        compose.mainClock.advanceTimeBy(300)
        assertTrue("$early ${light("Made-up reply 2")}", early < light("Made-up reply 2") - .1f)
    }

    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    @Test fun aSentTurnThatShowsAlreadyDoesNotFadeInAgain() {
        compose.setContent { AsbTheme(Palette()) { OpenChat() } }
        waitFor { shown(CHAT_EMPTY) }
        field.performTextInput("First words")
        send()
        waitFor { shown(MESSAGE_SENT) }
        compose.waitForIdle()
        val draft = model.chats.draft("local_1")
        assertEquals(1, draft.pending.size)
        fun light() = compose.onNodeWithText("First words").captureToImage().toPixelMap().let { map ->
            (0 until map.width).maxOf { x -> (0 until map.height).maxOf { y -> map[x, y].green } }
        }
        val full = light()
        chatReply = { MockResponse().setBody("""{"turns":[{"role":"user","text":"First words","atMs":5,"cut":false}],"more":false}""") }
        compose.mainClock.autoAdvance = false
        waitFor {
            compose.mainClock.advanceTimeByFrame()
            draft.pending.isEmpty()
        }
        repeat(3) {
            compose.mainClock.advanceTimeByFrame()
            assertEquals(full, light(), .01f)
        }
    }

    @Test fun theMemoryKeepsFiveGoodReadsAndForgetsThemWhenThePcSaysSo() {
        val chats = model.chats
        fun read(id: String, engine: String = "") = chats.keep(engine, id,
            ChatState(ChatReply(listOf(ChatTurn("user", "", "Words of $id", 1, false)), false), etag = id), ChatHistory())
        for (id in 1..5) read("$id")
        read("1")
        read("6")
        assertNull(chats.lastRead("", "2"))
        assertEquals("1", chats.lastRead("", "1")!!.state.etag)
        chats.keep("", "1", chatStateAfter(chats.lastRead("", "1")!!.state, AsbApi.ChatResult.Failed), ChatHistory())
        assertEquals("1", chats.lastRead("", "1")!!.state.etag)
        chats.keep("", "1", ChatState(none = true), ChatHistory())
        assertNull(chats.lastRead("", "1"))
        read("1", "other")
        chats.keep("", "3", ChatState(off = true), ChatHistory())
        assertNull(chats.lastRead("", "6"))
        assertNotNull(chats.lastRead("other", "1"))
        chats.draft("local_1").composer = Composer("Private words")
        chats.clear()
        assertNull(chats.lastRead("other", "1"))
        assertEquals("", chats.draft("local_1").composer.draft)
        // A read that ends late.
        read("1")
        assertNull(chats.lastRead("", "1"))
    }
}
