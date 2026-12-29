package local.asb.companion

import android.app.Application
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.semantics.ProgressBarRangeInfo
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.assertTouchHeightIsEqualTo
import androidx.compose.ui.test.assertTouchWidthIsEqualTo
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasProgressBarRangeInfo
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.isEnabled
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithContentDescription
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onParent
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToIndex
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeDown
import androidx.compose.ui.test.swipeLeft
import androidx.compose.ui.test.swipeUp
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.width
import androidx.test.core.app.ApplicationProvider
import java.net.URLDecoder
import java.util.Collections
import java.util.Locale
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonPrimitive
import local.asb.companion.data.AsbJson
import local.asb.companion.data.Thread
import local.asb.companion.data.UndeliveredMessage
import local.asb.companion.net.AsbApi
import local.asb.companion.ui.ATTACHMENTS_ON_PC
import local.asb.companion.ui.AttachmentKind
import local.asb.companion.ui.ChatScreen
import local.asb.companion.ui.Composer
import local.asb.companion.ui.MESSAGE_FAILED
import local.asb.companion.ui.MESSAGE_REFUSED_NOT_LIVE
import local.asb.companion.ui.MESSAGE_SENDING
import local.asb.companion.ui.MESSAGE_SENT
import local.asb.companion.ui.MESSAGE_SENT_AT_PROMPT
import local.asb.companion.ui.Mention
import local.asb.companion.ui.MessageComposer
import local.asb.companion.ui.PickedAttachment
import local.asb.companion.ui.SEND_ONLY_NOTE
import local.asb.companion.ui.undeliveredNotes
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.RecordedRequest
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

/** Working-path, protected once-rule / upload / mixed-version, and crash-regression UI tests for ChatScreen. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [36], application = Application::class)
class ChatScreenUiTest {
    @OptIn(ExperimentalTestApi::class)
    @get:Rule val compose = createComposeRule(effectContext = StandardTestDispatcher())

    private lateinit var tls: TlsTestServer
    private lateinit var api: AsbApi
    private val messages = Collections.synchronizedList(mutableListOf<RecordedRequest>())
    private val uploads = Collections.synchronizedList(mutableListOf<RecordedRequest>())
    private val chatPaths = Collections.synchronizedList(mutableListOf<String>())
    private var files = false
    @Volatile private var failHello = false
    private var failUploadOnCall = 0
    private var uploadGate: CountDownLatch? = null
    private var uploadCount = 0
    private var messageResponse: ((RecordedRequest) -> MockResponse)? = null
    @Volatile private var chatBody = """{"turns":[],"more":false}"""
    @Volatile private var chatDelayMs = 0L
    private val chatCalls = AtomicInteger(0)
    private val helloCalls = AtomicInteger(0)
    private val row = Thread(id = "local_1", provider = "claude-desktop-code", title = "Made-up chat", state = "idle",
        canMessage = true)
    private val textChat = """{"turns":[""" +
        """{"role":"user","text":"Ask one","atMs":1,"cut":false},""" +
        """{"role":"assistant","text":"Answer one","atMs":2,"cut":false}],"more":false}"""

    @Before fun start() {
        ApplicationProvider.getApplicationContext<Application>().getSharedPreferences("asb", Application.MODE_PRIVATE)
            .edit().putString("serverName", "the PC").apply()
        tls = TlsTestServer.start("ASB chat ui test") {
            dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse {
                    val path = request.path.orEmpty()
                    return when {
                        path == "/phone/v1/hello" -> {
                            helloCalls.incrementAndGet()
                            if (failHello) return MockResponse().setResponseCode(503).setBody("{}")
                            MockResponse().setBody("""{"api":1,"deviceId":"0123456789ab","chatTools":false,"files":$files}""")
                        }
                        path == "/phone/v1/files" -> {
                            uploads += request
                            uploadGate?.await(20, TimeUnit.SECONDS)
                            val call = ++uploadCount
                            if (failUploadOnCall == call) {
                                MockResponse().setResponseCode(429).setBody("""{"error":"Too many files. Try again in a minute."}""")
                            } else {
                                val fileId = String.format(Locale.US, "%032x", call)
                                val name = URLDecoder.decode(request.getHeader("X-ASB-File-Name").orEmpty(), "UTF-8")
                                MockResponse().setBody("""{"fileId":"$fileId","name":"$name","size":${request.bodySize}}""")
                            }
                        }
                        path.startsWith("/phone/v1/threads/") && path.contains("/chat") -> {
                            chatPaths += path
                            chatCalls.incrementAndGet()
                            MockResponse().setBody(chatBody).setBodyDelay(chatDelayMs, TimeUnit.MILLISECONDS)
                        }
                        path.endsWith("/message") -> {
                            messages += request
                            messageResponse?.invoke(request) ?: MockResponse().setBody("""{"sent":true}""")
                        }
                        else -> MockResponse().setResponseCode(404).setBody("""{"error":"Unused route."}""")
                    }
                }
            }
        }
        api = tls.api()
    }

    @After fun stop() = tls.shutdown()

    private fun show(
        shown: Thread = row,
        clock: () -> Long = System::currentTimeMillis,
        pickAttachments: ((AttachmentKind, (List<PickedAttachment>) -> Unit) -> Unit)? = null,
    ) = compose.setContent {
        ChatScreen(api, "", shown.id, shown, listOf(shown), onBack = {}, clock = clock, pickAttachments = pickAttachments)
    }

    private fun textShown(text: String) = compose.onAllNodesWithText(text).fetchSemanticsNodes().isNotEmpty()
    private fun youLabels() = compose.onAllNodesWithText("You").fetchSemanticsNodes().size
    private fun descriptionShown(description: String) =
        compose.onAllNodesWithContentDescription(description).fetchSemanticsNodes().isNotEmpty()
    private fun requestBodyJson(request: RecordedRequest): JsonObject =
        AsbJson.parseToJsonElement(request.body.readUtf8()) as JsonObject

    @Test fun attachmentControlsFitBesideALongNameAndExposeUploadProgressOnce() {
        val name = "long-name-".repeat(20) + ".png"
        val file = PickedAttachment("key", name, 10L, readBytes = { null }, progress = .5f)
        compose.setContent {
            MessageComposer(Composer(attachments = listOf(file)), working = false, field = TextFieldValue(),
                mention = Mention(), limit = 100, onField = {}, onPick = {}, onSend = {}, attach = true)
        }
        for (label in listOf("Attach file", "Remove $name")) {
            compose.onNodeWithContentDescription(label).assertIsDisplayed()
                .assertTouchWidthIsEqualTo(48.dp).assertTouchHeightIsEqualTo(48.dp)
        }
        // A long name ellipsizes; it never squeezes the Remove button.
        assertEquals(32.dp, compose.onNodeWithContentDescription("Remove $name").getUnclippedBoundsInRoot().width)
        val bar = compose.onNode(hasProgressBarRangeInfo(ProgressBarRangeInfo(.5f, 0f..1f)))
            .assertIsDisplayed().fetchSemanticsNode()
        // Material extends the semantics bounds beyond the canvas, even if its height is zero.
        assertTrue(bar.layoutInfo.getModifierInfo().last().coordinates.size.height > 0)
    }

    @Test fun anEmptyFieldDisablesSendAndAClickPostsTheExactText() {
        chatBody = textChat
        show()
        compose.waitUntil(20_000) { textShown("Answer one") }
        compose.onNodeWithContentDescription("Send").assertIsNotEnabled()
        compose.onNode(hasSetTextAction()).performTextInput("Hello from the test")
        compose.onNodeWithContentDescription("Send").assertIsEnabled()
        compose.onNodeWithContentDescription("Send").performClick()
        compose.waitUntil(20_000) { messages.isNotEmpty() }
        assertEquals(1, messages.size)
        assertEquals("/phone/v1/threads/local_1/message", messages[0].path)
        assertEquals("Hello from the test", requestBodyJson(messages[0])["text"]!!.jsonPrimitive.content)
    }

    @Test fun aSendOnlyAgyRowAsksNoChatAndPostsTheMessageFromItsComposer() {
        val agy = Thread(id = "agy:88888888-8888-4888-8888-888888888888", provider = "antigravity", title = "Made-up agy",
            state = "idle", canMessage = true, undelivered = listOf(
                UndeliveredMessage(120000, "expired-in-mailbox", "New preview"),
                UndeliveredMessage(60000, "agy-not-at-stop", "Old preview"),
            ))
        compose.setContent { ChatScreen(api, "", agy.id, agy, listOf(agy), onBack = {}) }
        compose.waitUntil(20_000) { textShown(SEND_ONLY_NOTE) }
        val notes = undeliveredNotes(agy)
        val oldNote = compose.onNodeWithText(notes[0]).assertIsDisplayed().getUnclippedBoundsInRoot()
        val newNote = compose.onNodeWithText(notes[1]).assertIsDisplayed().getUnclippedBoundsInRoot()
        assertTrue(oldNote.top < newNote.top)
        assertEquals(0, chatCalls.get())
        compose.onNode(hasSetTextAction()).performTextInput("Hello agy")
        compose.waitUntil(20_000) { compose.onAllNodes(hasContentDescription("Send") and isEnabled()).fetchSemanticsNodes().isNotEmpty() }
        compose.onNodeWithContentDescription("Send").performClick()
        compose.waitUntil(20_000) { messages.isNotEmpty() }
        assertEquals("Hello agy", requestBodyJson(messages[0])["text"]!!.jsonPrimitive.content)
        compose.waitUntil(20_000) { textShown(MESSAGE_SENT_AT_PROMPT) }
        assertEquals(0, chatCalls.get())
    }

    @Test fun backDuringUploadStillSendsOnceWithUploadedFile() {
        files = true
        val gate = CountDownLatch(1)
        uploadGate = gate
        val visible = mutableStateOf(true)
        val shown = row.copy(canAttach = true)
        compose.setContent {
            if (visible.value) ChatScreen(api, "", shown.id, shown, listOf(shown), onBack = {},
                pickAttachments = { _, deliver ->
                    deliver(listOf(PickedAttachment("k1", "photo.png", 10L, readBytes = { ByteArray(10) })))
                })
        }
        compose.waitUntil(20_000) { descriptionShown("Attach file") }
        compose.onNodeWithContentDescription("Attach file").performClick()
        compose.onNodeWithText("Photo").performClick()
        compose.onNodeWithContentDescription("Send").performClick()
        try {
            compose.waitUntil(20_000) { uploads.isNotEmpty() }
            // The turn shows before the upload ends.
            assertTrue(textShown(ATTACHMENTS_ON_PC))
            visible.value = false
            compose.onNode(hasSetTextAction()).assertDoesNotExist()
        } finally {
            gate.countDown()
        }
        compose.waitUntil(5_000) { messages.isNotEmpty() }
        val sent = requestBodyJson(messages.single())
        assertEquals(listOf("00000000000000000000000000000001"), (sent["files"] as JsonArray).map { it.jsonPrimitive.content })
    }

    @Test fun backDuringTextSendReopensWithoutDraftOrDuplicate() {
        val gate = CountDownLatch(1)
        messageResponse = {
            gate.await(20, TimeUnit.SECONDS)
            MockResponse().setBody("""{"sent":true}""")
        }
        chatBody = textChat
        val visible = mutableStateOf(true)
        compose.setContent {
            if (visible.value) ChatScreen(api, "", row.id, row, listOf(row), onBack = {})
        }
        compose.waitUntil(20_000) { textShown("Answer one") }
        compose.onNode(hasSetTextAction()).performTextInput("Send once")
        compose.onNodeWithContentDescription("Send").performClick()
        try {
            compose.waitUntil(20_000) { messages.isNotEmpty() }
            visible.value = false
            compose.onNode(hasSetTextAction()).assertDoesNotExist()
            visible.value = true
            compose.onNodeWithContentDescription("Send").assertIsNotEnabled()
        } finally {
            gate.countDown()
        }
        compose.waitUntil(20_000) { textShown("Answer one") }
        compose.onNode(hasSetTextAction()).assertTextContains("")
        val sent = requestBodyJson(messages.single())
        assertEquals("Send once", sent["text"]!!.jsonPrimitive.content)
        assertTrue(sent["messageId"]!!.jsonPrimitive.content.isNotBlank())
    }

    @Test fun tappingAttachShowsChipAndSendUploadsThenPostsMessageWithFiles() {
        files = true
        chatBody = textChat
        val fakePng = byteArrayOf(0x89.toByte(), 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4)
        var pickedKind: AttachmentKind? = null
        show(
            shown = row.copy(canAttach = true),
            pickAttachments = { kind, deliver ->
                pickedKind = kind
                deliver(listOf(PickedAttachment("k1", "photo.png", fakePng.size.toLong(), readBytes = { fakePng })))
            },
        )
        compose.waitUntil(20_000) { descriptionShown("Attach file") }
        compose.onNodeWithContentDescription("Attach file").performClick()
        compose.onNodeWithText("Photo").performClick()
        assertEquals(AttachmentKind.Photo, pickedKind)
        compose.waitUntil(20_000) { textShown("photo.png, 12 B") }
        compose.onNodeWithContentDescription("Send").performClick()
        compose.waitUntil(20_000) { messages.isNotEmpty() }
        assertEquals(1, uploads.size)
        assertEquals("photo.png", uploads[0].getHeader("X-ASB-File-Name"))
        val sent = requestBodyJson(messages[0])
        assertEquals(listOf("00000000000000000000000000000001"), (sent["files"] as JsonArray).map { it.jsonPrimitive.content })
        // The draft chip goes. The sent turn shows the file under its own line, until the chat has the real turn.
        compose.waitUntil(20_000) { !descriptionShown("Remove photo.png") }
        assertTrue(textShown(ATTACHMENTS_ON_PC))
        assertTrue(textShown("photo.png, 12 B"))
    }

    @Test fun aPickedFileUploadsBeforeSendOneAtATimeAndRemoveStopsIt() {
        files = true
        chatBody = textChat
        val gate = CountDownLatch(1)
        uploadGate = gate
        show(shown = row.copy(canAttach = true), pickAttachments = { _, deliver ->
            deliver(listOf(
                PickedAttachment("k1", "one.png", 10L, readBytes = { ByteArray(10) { 1 } }),
                PickedAttachment("k2", "two.txt", 12L, readBytes = { ByteArray(12) { 2 } }),
            ))
        })
        compose.waitUntil(20_000) { descriptionShown("Attach file") }
        compose.onNodeWithContentDescription("Attach file").performClick()
        compose.onNodeWithText("File").performClick()
        try {
            compose.waitUntil(20_000) { uploads.size == 1 && textShown("one.png, 10 B · 100%") }
            assertTrue(textShown("two.txt, 12 B"))
            compose.onNodeWithContentDescription("Remove one.png").performClick()
            // The PC still holds the first file, so the second one can start only after the first one stopped.
            compose.waitUntil(20_000) { uploads.size == 2 }
        } finally {
            gate.countDown()
        }
        compose.waitUntil(20_000) { textShown("two.txt, 12 B") }
        assertEquals(listOf("one.png", "two.txt"), uploads.map { it.getHeader("X-ASB-File-Name") })
        assertEquals(0, messages.size)
        compose.onNodeWithContentDescription("Send").performClick()
        compose.waitUntil(20_000) { messages.isNotEmpty() }
        assertEquals(2, uploads.size)
        assertEquals(1, (requestBodyJson(messages.single())["files"] as JsonArray).size)
    }

    @Test fun attachButtonStaysHiddenWhenHelloFilesIsFalse() {
        files = false
        chatBody = textChat
        show(shown = row.copy(canAttach = true))
        compose.waitUntil(20_000) { textShown("Answer one") }
        assertFalse(descriptionShown("Attach file"))
    }

    @Test fun attachButtonShowsWhenTheSwitchCameOnAfterTheHelloOfTheList() {
        runBlocking { api.hello("") }
        files = true
        chatBody = textChat
        show(shown = row.copy(canAttach = true))
        compose.waitUntil(20_000) { descriptionShown("Attach file") && textShown("Answer one") }
        assertEquals(2, helloCalls.get())
    }

    /** A chat that opens with an old hello while its row is not live, then the row becomes live. */
    private fun rowBecomesLive(helloFails: Boolean = false) {
        runBlocking { api.hello("") }
        chatBody = textChat
        val shown = mutableStateOf(row.copy(canMessage = false, messageReason = "not-live"))
        compose.setContent { ChatScreen(api, "", row.id, shown.value, listOf(shown.value), onBack = {}) }
        compose.waitUntil(20_000) { textShown("Answer one") }
        assertEquals(1, helloCalls.get())
        files = true
        failHello = helloFails
        shown.value = row.copy(canAttach = true)
    }

    @Test fun attachButtonShowsWhenTheRowBecomesLiveWhileTheChatIsOpen() {
        rowBecomesLive()
        compose.waitUntil(20_000) { descriptionShown("Attach file") }
        assertEquals(2, helloCalls.get())
    }

    @Test fun aFailedHelloIsReadAgainOnlyAtTheNextStart() {
        rowBecomesLive(helloFails = true)
        compose.waitUntil(20_000) { helloCalls.get() == 2 }
        val reads = chatCalls.get()
        compose.waitUntil(20_000) { chatCalls.get() >= reads + 2 }
        assertEquals(2, helloCalls.get())
        assertFalse(descriptionShown("Attach file"))
        failHello = false
        // The read after a send starts the poll again.
        compose.onNode(hasSetTextAction()).performTextInput("Hello")
        compose.onNodeWithContentDescription("Send").performClick()
        compose.waitUntil(20_000) { descriptionShown("Attach file") }
        assertEquals(3, helloCalls.get())
    }

    @Test fun failedUploadKeepsDraftAndChipsAndRetryReusesUploadedId() {
        files = true
        failUploadOnCall = 2
        chatBody = textChat
        show(
            shown = row.copy(canAttach = true),
            clock = { 1_000_000L },
            pickAttachments = { _, deliver ->
                deliver(listOf(
                    PickedAttachment("k1", "one.png", 10L, readBytes = { ByteArray(10) { 1 } }),
                    PickedAttachment("k2", "two.txt", 12L, readBytes = { ByteArray(12) { 2 } }),
                ))
            },
        )
        compose.waitUntil(20_000) { descriptionShown("Attach file") }
        compose.onNode(hasSetTextAction()).performTextInput("Check both")
        compose.onNodeWithContentDescription("Attach file").performClick()
        compose.onNodeWithText("File").performClick()
        // The files upload at the pick, so the refusal shows before Send.
        compose.waitUntil(20_000) { textShown("Too many files. Try again in a minute.") }
        assertTrue(textShown("one.png, 10 B") && textShown("two.txt, 12 B"))
        assertEquals(2, uploads.size)
        assertEquals(0, messages.size)
        compose.onNode(hasSetTextAction()).assertTextContains("Check both", substring = true)
        failUploadOnCall = 0
        compose.onNodeWithContentDescription("Send").performClick()
        compose.waitUntil(20_000) { messages.isNotEmpty() }
        assertEquals(3, uploads.size)
        assertEquals("two.txt", uploads[2].getHeader("X-ASB-File-Name"))
        val sent = requestBodyJson(messages[0])
        assertEquals(listOf("00000000000000000000000000000001", "00000000000000000000000000000003"),
            (sent["files"] as JsonArray).map { it.jsonPrimitive.content })
    }

    @Test fun retryAfterNotConfirmedReusesTheSameMessageIdAndRefusalShowsExpectedNote() {
        chatBody = textChat
        var attempt = 0
        messageResponse = {
            attempt++
            when (attempt) {
                1 -> MockResponse().setResponseCode(500).setBody("{}")
                2 -> MockResponse().setBody("""{"sent":true}""")
                else -> MockResponse().setResponseCode(409)
                    .setBody("""{"error":"Open the session on the PC to send a message."}""")
            }
        }
        show()
        compose.waitUntil(20_000) { textShown("Answer one") }
        val owned = youLabels()
        compose.onNode(hasSetTextAction()).performTextInput("Retry me")
        compose.onNodeWithContentDescription("Send").performClick()
        compose.waitUntil(20_000) { textShown(MESSAGE_FAILED) && descriptionShown("Retry") }
        // The text that the send showed at once is gone with the failure; Retry shows it again.
        assertEquals(owned, youLabels())
        compose.onNodeWithContentDescription("Retry").performClick()
        compose.waitUntil(20_000) { messages.size == 2 && textShown(MESSAGE_SENT) }
        assertEquals(owned + 1, youLabels())
        val first = requestBodyJson(messages[0])
        val second = requestBodyJson(messages[1])
        assertEquals(first["messageId"]!!.jsonPrimitive.content, second["messageId"]!!.jsonPrimitive.content)
        compose.onNode(hasSetTextAction()).performTextInput("Closed now")
        compose.onNodeWithContentDescription("Send").performClick()
        compose.waitUntil(20_000) { textShown(MESSAGE_REFUSED_NOT_LIVE) }
    }

    @Test fun aNotConfirmedSendTurnsSentWhenTheChatShowsItWithNoNewRequest() {
        chatBody = textChat
        messageResponse = { MockResponse().setResponseCode(500).setBody("{}") }
        show(clock = { 1_000L })
        compose.waitUntil(20_000) { textShown("Answer one") }
        compose.onNode(hasSetTextAction()).performTextInput("Phone hello")
        compose.onNodeWithContentDescription("Send").performClick()
        compose.waitUntil(20_000) { textShown(MESSAGE_FAILED) && descriptionShown("Retry") }
        assertEquals(1, messages.size)
        val phone = """{"role":"peer","name":"Phone","text":"[Sent from the owner's phone (Pixel) through ASB.]\nPhone hello","atMs":2000,"cut":false,"fromPhone":true}"""
        chatBody = """{"turns":[{"role":"user","text":"Ask one","atMs":1,"cut":false},$phone],"more":false}"""
        compose.waitUntil(20_000) { textShown(MESSAGE_SENT) }
        assertFalse(descriptionShown("Retry"))
        assertEquals("", compose.onNode(hasSetTextAction()).fetchSemanticsNode().config[SemanticsProperties.EditableText].text)
        assertEquals(1, messages.size)
    }

    @Test fun pendingTurnShowsBeforeSentFreesTheFieldAndGoesWhenTheChatHasTheTurn() {
        // A slow send, to see the screen while the reply is on its way. A known hello, as when the list was open before the chat.
        chatBody = textChat
        runBlocking { api.hello("") }
        messageResponse = { MockResponse().setBody("{}").setBodyDelay(1_500, TimeUnit.MILLISECONDS) }
        show(clock = { 1_000_000_000L })
        compose.waitUntil(20_000) { textShown("Answer one") }
        assertEquals(1, helloCalls.get())
        val owned = youLabels()
        val field = compose.onNode(hasSetTextAction())
        field.performTextInput("Phone fast")
        compose.onNodeWithContentDescription("Send").performClick()
        compose.waitUntil(20_000) { textShown(MESSAGE_SENDING) && youLabels() == owned + 1 }
        // The field is enabled, so the keyboard stays open. It takes the next text, and Send waits for the answer.
        field.assertIsEnabled().assertTextContains("")
        field.performTextInput("Next")
        compose.waitUntil(20_000) { textShown("Next") }
        compose.onNodeWithContentDescription("Send").assertIsNotEnabled()
        compose.waitUntil(20_000) { textShown(MESSAGE_SENT) && chatCalls.get() >= 2 }
        field.assertTextContains("Next")
        compose.onNodeWithContentDescription("Send").assertIsEnabled()
        assertEquals(1, helloCalls.get())
        assertEquals(1, messages.size)
        assertTrue(textShown("Phone fast"))
        assertEquals(owned + 1, youLabels())
        // The PC's clock is far behind the phone's: only the previous turn time (2) matters.
        val phone = """{"role":"peer","name":"Phone","text":"[Sent from the owner's phone (Pixel) through ASB.]\nPhone fast","atMs":3,"cut":false,"fromPhone":true}"""
        chatBody = """{"turns":[{"role":"user","text":"Kept","atMs":1,"cut":false},$phone],"more":false}"""
        compose.waitUntil(20_000) { textShown("Kept") }
        // The real turn replaced the echo: the earlier turns plus one phone turn, all labeled You.
        assertEquals(2, youLabels())
        assertEquals(1, compose.onAllNodesWithText("Phone fast").fetchSemanticsNodes().size)
        assertEquals(1, messages.size)
    }

    @Test fun composerStartsAtTheBottomWhileTheFirstChatLoadsAndTheListStartsAtTheEnd() {
        chatDelayMs = 1_500
        chatBody = (1..30).joinToString(",", """{"turns":[""", """],"more":false}""") {
            """{"role":"assistant","text":"Made-up reply $it","atMs":$it,"cut":false}"""
        }
        show()
        compose.waitUntil(20_000) { chatCalls.get() > 0 && descriptionShown("Send") }
        val send = compose.onNodeWithContentDescription("Send")
        val before = send.assertIsDisplayed().getUnclippedBoundsInRoot()
        val screen = compose.onRoot().getUnclippedBoundsInRoot()
        assertTrue(before.top > screen.bottom * .7f)
        compose.waitUntil(20_000) { textShown("Made-up reply 30") }
        val after = send.assertIsDisplayed().getUnclippedBoundsInRoot()
        assertEquals(before, after)
        assertFalse(textShown("Made-up reply 1"))
    }

    @Config(qualifiers = "w380dp-h840dp-mdpi")
    @Test fun transcriptExtendsBehindComposerAndKeepsLastReplyAndJumpClear() {
        chatBody = (1..30).joinToString(",", """{"turns":[""", """],"more":false}""") {
            """{"role":"assistant","text":"Made-up reply $it","atMs":$it,"cut":false}"""
        }
        show()
        compose.waitUntil(20_000) { textShown("Made-up reply 30") }
        val list = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex))
        val field = compose.onNode(hasSetTextAction())
        val composer = field.onParent()
        fun checkEnd() {
            val band = composer.getUnclippedBoundsInRoot()
            val viewport = list.getUnclippedBoundsInRoot()
            val last = compose.onNodeWithText("Made-up reply 30").assertIsDisplayed().getUnclippedBoundsInRoot()
            assertEquals(viewport.bottom, band.bottom)
            assertTrue("$last $band $viewport", last.top >= viewport.top && last.bottom <= band.top - 16.dp)
        }
        checkEnd()
        assertFalse(composer.fetchSemanticsNode().layoutInfo.getModifierInfo().any {
            it.modifier.javaClass.simpleName.contains("Background")
        })
        val before = composer.getUnclippedBoundsInRoot()
        field.performTextInput("First line\nSecond line\nThird line")
        checkEnd()
        val grown = composer.getUnclippedBoundsInRoot()
        assertTrue(grown.top < before.top)
        list.performScrollToIndex(0)
        compose.waitUntil(20_000) { descriptionShown("Jump to latest") }
        val arrow = compose.onNodeWithContentDescription("Jump to latest").assertIsDisplayed()
        assertTrue(arrow.getUnclippedBoundsInRoot().bottom <= grown.top)
    }

    @Test fun largeMarkdownTableRendersAndScrollsWithoutCrashing() {
        val header = (0 until 8).joinToString(" | ", "| ", " |") { "Col$it" }
        val separator = (0 until 8).joinToString("|", "|", "|") { "---" }
        val rows = (0 until 30).joinToString("\\n") { r ->
            (0 until 8).joinToString(" | ", "| ", " |") { c -> "R${r}C$c" }
        }
        val markdown = "$header\\n$separator\\n$rows"
        chatBody = """{"turns":[{"role":"assistant","text":"$markdown","atMs":1,"cut":false}],"more":false}"""
        show()
        compose.waitUntil(20_000) { textShown("Col0") }
        compose.onNodeWithText("R29C7").assertExists()
        val listNode = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex))
        listNode.performScrollToIndex(0)
        listNode.performTouchInput { swipeLeft(); swipeUp(); swipeDown() }
        compose.waitForIdle()
        compose.onNodeWithText("Col0").assertExists()
    }
}
