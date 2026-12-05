package local.asb.companion

import android.Manifest
import android.app.Application
import android.view.View
import android.view.accessibility.AccessibilityManager
import java.net.InetAddress
import java.util.concurrent.TimeUnit
import androidx.test.core.app.ApplicationProvider
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.width
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalView
import local.asb.companion.ui.SessionChatButton
import java.util.Collections
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isDialog
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithContentDescription
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToIndex
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTextReplacement
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.click
import androidx.compose.ui.test.swipeDown
import androidx.compose.ui.test.swipeLeft
import androidx.compose.ui.test.swipeUp
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonPrimitive
import local.asb.companion.data.AsbJson
import local.asb.companion.data.Endpoint
import local.asb.companion.data.Thread
import local.asb.companion.net.AsbApi
import local.asb.companion.net.MemoryPaths
import local.asb.companion.net.sha256Hex
import local.asb.companion.net.VoiceReply
import local.asb.companion.ui.ATTACHMENTS_ON_PC
import local.asb.companion.ui.AttachmentKind
import local.asb.companion.ui.CHAT_EMPTY
import local.asb.companion.ui.CHAT_FAILED
import local.asb.companion.ui.CHAT_POLL_MS
import local.asb.companion.ui.CHAT_CANNOT_REACH_PC
import local.asb.companion.ui.CHAT_TURN_CUT
import local.asb.companion.ui.DRAFT_CUT_NOTICE
import local.asb.companion.ui.DRAFT_LIMIT
import local.asb.companion.ui.DRAFT_OVER_LIMIT_NOTICE
import local.asb.companion.ui.STOP_RECORDING_BACK
import local.asb.companion.ui.Mention
import local.asb.companion.ui.MentionItem
import local.asb.companion.ui.MentionList
import local.asb.companion.ui.activityColors
import local.asb.companion.ui.DRAFT_LIMIT_ANNOUNCEMENT
import local.asb.companion.ui.JUMP_TO_LATEST
import local.asb.companion.ui.JUMP_TO_LATEST_NEW_REPLY
import local.asb.companion.ui.MESSAGE_FAILED
import local.asb.companion.ui.MESSAGE_LIMIT
import local.asb.companion.ui.MESSAGE_REFUSED_NOT_LIVE
import local.asb.companion.ui.MESSAGE_SENT
import local.asb.companion.ui.MESSAGE_SENT_AT_PROMPT
import local.asb.companion.ui.OPEN_ON_PC
import local.asb.companion.ui.SEND_ONLY_NOTE
import local.asb.companion.ui.ChatScreen
import local.asb.companion.ui.DeviceVoiceAudio
import local.asb.companion.ui.PickedAttachment
import local.asb.companion.ui.VOICE_NO_SPEECH
import local.asb.companion.ui.VOICE_RECORDING_STARTED
import local.asb.companion.ui.VOICE_STOP_HINT
import local.asb.companion.ui.VoiceAudio
import org.robolectric.Shadows
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

/**
 * The chat screen as the user uses it, on the real ChatScreen composable and a MockWebServer: the composer's Send state, the
 * message body, the `@` mention pick, and an open tool run. Nothing touches a phone, a PC, or a file.
 */
/** A fake mic: it records nothing, has a set input level, and returns one made-up text. */
private class FakeVoiceAudio(private val text: String) : VoiceAudio {
    var started = false
    var starts = 0
    @Volatile var transcribed = false
    @Volatile var micLevel = 0
    override fun start() { started = true; starts++ }
    override fun stop() {}
    override fun cancel() {}
    override fun level(): Int = micLevel
    override suspend fun transcribe(): VoiceReply {
        transcribed = true
        return VoiceReply.Text(text, false)
    }
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [36], application = Application::class)
class ChatScreenUiTest {
    @get:Rule val compose = createComposeRule()

    private lateinit var server: MockWebServer
    private lateinit var api: AsbApi
    private val messages = Collections.synchronizedList(mutableListOf<RecordedRequest>())
    private val uploads = Collections.synchronizedList(mutableListOf<RecordedRequest>())
    private val chatPaths = Collections.synchronizedList(mutableListOf<String>())
    private val opens = Collections.synchronizedList(mutableListOf<RecordedRequest>())
    private var chatTools = false
    private var transcribe = false
    private var files = false
    private var failUploadOnCall = 0
    private var uploadCount = 0
    private var openError = false
    private var openDelayMs = 0L
    private var messageResponse: ((RecordedRequest) -> MockResponse)? = null
    @Volatile private var failChat = false
    @Volatile private var chatBody = """{"turns":[],"more":false}"""
    // The chat route's reply number: a 304 while [chatNotModified], so the screen keeps its list. The ETag is fixed.
    private val chatCalls = java.util.concurrent.atomic.AtomicInteger(0)
    private val chatIfNoneMatch = Collections.synchronizedList(mutableListOf<String?>())
    @Volatile private var chatNotModified = false
    private val chatEtag = "W/\"77-1000-30-0\""
    private val row = Thread(id = "local_1", provider = "claude-desktop-code", title = "Made-up chat", state = "idle",
        canMessage = true)
    // A local Desktop row of a session that is not live: the chat offers Open on PC.
    private val closed = Thread(id = "local_3", provider = "claude-desktop-code", title = "Made-up closed chat",
        canMessage = false, messageReason = "not-live", canOpen = true)
    private val mentionRow = Thread(id = "local_2", provider = "claude-desktop-code", title = "Pixel budget",
        reference = "asb:1/claude-desktop-code/made-up", updatedAtMs = 1)

    @Before fun start() {
        // The paired PC's saved name: the Open on PC line names it, as the list banner does. The Robolectric app has its own
        // preferences, so nothing reaches a real pairing.
        ApplicationProvider.getApplicationContext<Application>().getSharedPreferences("asb", Application.MODE_PRIVATE)
            .edit().putString("serverName", "the PC").apply()
        val certificate = HeldCertificate.Builder().commonName("ASB chat ui test").ecdsa256().build()
        val fingerprint = sha256Hex(certificate.certificate.encoded)
        server = MockWebServer().apply {
            useHttps(HandshakeCertificates.Builder().heldCertificate(certificate).build().sslSocketFactory(), false)
            dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse {
                    val path = request.path.orEmpty()
                    return when {
                        path == "/phone/v1/hello" -> MockResponse().setBody(
                            """{"api":1,"deviceId":"0123456789ab","chatTools":$chatTools,"transcribe":$transcribe,"files":$files}""")
                        path == "/phone/v1/files" -> {
                            uploads += request
                            val call = ++uploadCount
                            if (failUploadOnCall == call) {
                                MockResponse().setResponseCode(429).setBody("""{"error":"Too many files. Try again in a minute."}""")
                            } else {
                                val fileId = String.format(java.util.Locale.US, "%032x", call)
                                val name = java.net.URLDecoder.decode(request.getHeader("X-ASB-File-Name").orEmpty(), "UTF-8")
                                MockResponse().setBody("""{"fileId":"$fileId","name":"$name","size":${request.bodySize}}""")
                            }
                        }
                        path.startsWith("/phone/v1/threads/") && path.contains("/chat") ->
                            {
                                chatPaths += path
                                chatIfNoneMatch += request.getHeader("If-None-Match")
                                chatCalls.incrementAndGet()
                                if (failChat) MockResponse().setResponseCode(503).setBody("{}")
                                else if (chatNotModified && request.getHeader("If-None-Match") == chatEtag) {
                                    MockResponse().setResponseCode(304)
                                } else {
                                    MockResponse().setHeader("ETag", chatEtag).setBody(chatBody)
                                }
                            }
                        path.endsWith("/message") ->
                            {
                                messages += request
                                messageResponse?.invoke(request) ?: MockResponse().setBody("""{"sent":true}""")
                            }
                        path.endsWith("/open") ->
                            {
                                opens += request
                                val reply = if (openError) MockResponse().setResponseCode(500)
                                    .setBody("""{"error":"ASB cannot open it now."}""")
                                else MockResponse().setBody("""{"opened":true}""")
                                if (openDelayMs > 0) reply.setBodyDelay(openDelayMs, TimeUnit.MILLISECONDS)
                                reply
                            }
                        else -> MockResponse().setResponseCode(404).setBody("""{"error":"Unused route."}""")
                    }
                }
            }
            start(InetAddress.getByName("127.0.0.1"), 0)
        }
        api = AsbApi(MemoryPaths(listOf(Endpoint("lan", "127.0.0.1"))), server.port, fingerprint, "t".repeat(43))
    }

    @After fun stop() = server.shutdown()

    private fun show(
        shown: Thread = row,
        audio: VoiceAudio? = null,
        clock: () -> Long = System::currentTimeMillis,
        pickAttachments: ((AttachmentKind, (List<PickedAttachment>) -> Unit) -> Unit)? = null,
        onBack: () -> Unit = {},
    ) = compose.setContent {
        ChatScreen(api, "", shown.id, shown, listOf(shown, mentionRow), onBack = onBack,
            makeVoiceAudio = { audio ?: DeviceVoiceAudio(it, api, "") },
            voiceClock = clock,
            pickAttachments = pickAttachments)
    }

    private fun textShown(text: String) = compose.onAllNodesWithText(text).fetchSemanticsNodes().isNotEmpty()

    private fun descriptionShown(description: String) =
        compose.onAllNodesWithContentDescription(description).fetchSemanticsNodes().isNotEmpty()

    private fun requestText(request: RecordedRequest): String =
        (AsbJson.parseToJsonElement(request.body.readUtf8()) as JsonObject)["text"]!!.jsonPrimitive.content

    private fun requestBodyJson(request: RecordedRequest): JsonObject =
        AsbJson.parseToJsonElement(request.body.readUtf8()) as JsonObject

    private val textChat = """{"turns":[""" +
        """{"role":"user","text":"Ask one","atMs":1,"cut":false},""" +
        """{"role":"assistant","text":"Answer one","atMs":2,"cut":false}],"more":false}"""

    @Test fun anEmptyFieldDisablesSendAndAClickPostsTheExactText() {
        chatBody = textChat
        show()
        compose.waitUntil(20_000) { textShown("Answer one") }
        compose.onNodeWithText("Send").assertIsNotEnabled()
        compose.onNode(hasSetTextAction()).performTextInput("Hello from the test")
        compose.onNodeWithText("Send").assertIsEnabled()
        compose.onNodeWithText("Send").performClick()
        compose.waitUntil(20_000) { messages.isNotEmpty() }
        assertEquals(1, messages.size)
        assertEquals("POST", messages[0].method)
        assertEquals("/phone/v1/threads/local_1/message", messages[0].path)
        assertEquals("Hello from the test", requestText(messages[0]))
    }

    @Test fun aMentionPickPutsTheTokenInTheFieldAndTheSendKeepsIt() {
        chatBody = textChat
        show()
        compose.waitUntil(20_000) { textShown("Answer one") }
        compose.onNode(hasSetTextAction()).performTextInput("@Pix")
        compose.onNodeWithContentDescription("Pixel budget").performClick()
        compose.onNode(hasSetTextAction())
            .assertTextContains("@Pixel budget (asb:1/claude-desktop-code/made-up) ", substring = true)
        compose.onNodeWithText("Send").assertIsEnabled()
        compose.onNodeWithText("Send").performClick()
        compose.waitUntil(20_000) { messages.isNotEmpty() }
        assertEquals("@Pixel budget (asb:1/claude-desktop-code/made-up) ", requestText(messages[0]))
    }

    @Test fun aSendOnlyAgyRowAsksNoChatAndPostsTheMessageFromItsComposer() {
        // A live agy row: no chat reader (chat is absent), canMessage true.
        val agy = Thread(id = "agy:88888888-8888-4888-8888-888888888888", provider = "antigravity", title = "Made-up agy",
            state = "idle", canMessage = true)
        compose.setContent {
            val open = remember { mutableStateOf(false) }
            if (open.value) ChatScreen(api, "", agy.id, agy, listOf(agy), onBack = {})
            else SessionChatButton(agy, true, Color.Gray, Color.Blue) { open.value = true }
        }
        compose.onNodeWithText("Chat").assertDoesNotExist()
        compose.onNodeWithText("Message").performClick()
        compose.waitUntil(20_000) { textShown(SEND_ONLY_NOTE) }
        // No /chat request at all: the screen is send-only.
        assertEquals(0, chatCalls.get())
        assertEquals(0, chatPaths.size)
        compose.onNode(hasSetTextAction()).performTextInput("Hello agy")
        compose.onNodeWithText("Send").assertIsEnabled()
        compose.onNodeWithText("Send").performClick()
        compose.waitUntil(20_000) { messages.isNotEmpty() }
        assertEquals("/phone/v1/threads/agy:88888888-8888-4888-8888-888888888888/message", messages[0].path)
        assertEquals("Hello agy", requestText(messages[0]))
        compose.waitUntil(20_000) { textShown(MESSAGE_SENT_AT_PROMPT) }
        assertEquals(1, messages.size)
        assertEquals(0, chatCalls.get())
    }

    @Test fun anOpenTapCallsOpenOnceAndLeavesTheOpenedLine() {
        chatBody = """{"turns":[],"more":false}"""
        show(closed)
        compose.waitUntil(20_000) { textShown("Open on PC") }
        compose.onNodeWithText("Open on PC").performClick()
        compose.waitUntil(20_000) { textShown("Opened on the PC") }
        assertEquals(1, opens.size)
        assertEquals("POST", opens[0].method)
        assertEquals("/phone/v1/threads/local_3/open", opens[0].path)
        // A live row would show the composer, not the button.
        assertFalse(textShown("Send"))
    }

    @Test fun aSecondTapDuringTheOpenRunDoesNothingAndTheButtonShowsOpening() {
        chatBody = """{"turns":[],"more":false}"""
        openDelayMs = 800
        show(closed)
        compose.waitUntil(20_000) { textShown("Open on PC") }
        compose.onNodeWithText("Open on PC").performClick()
        compose.waitUntil(20_000) { textShown("Opening…") }
        // The button is disabled while the open runs, so a second tap cannot act.
        compose.onNodeWithText("Opening…").assertIsNotEnabled()
        compose.waitUntil(20_000) { textShown("Opened on the PC") }
        assertEquals(1, opens.size)
    }

    @Test fun aFailedOpenShowsTheServerTextAndTheButtonWorksAgain() {
        chatBody = """{"turns":[],"more":false}"""
        openError = true
        show(closed)
        compose.waitUntil(20_000) { textShown("Open on PC") }
        compose.onNodeWithText("Open on PC").performClick()
        compose.waitUntil(20_000) { textShown("ASB cannot open it now.") }
        assertEquals(1, opens.size)
        // The button is back, and a second tap runs the open again.
        openError = false
        compose.onNodeWithText("Open on PC").performClick()
        compose.waitUntil(20_000) { textShown("Opened on the PC") }
        assertEquals(2, opens.size)
    }

    @Test fun noOpenButtonForAMemberRow() {
        chatBody = """{"turns":[],"more":false}"""
        show(closed.copy(id = "m:aaaaaaaaaaaaaaaa:claude-desktop-code:1", remote = true, machineName = "workLP"))
        compose.waitUntil(20_000) { textShown("Read-only on the phone. Open this session on workLP to reply.") }
        compose.onNodeWithContentDescription(OPEN_ON_PC).assertDoesNotExist()
        assertFalse(textShown("Open on PC"))
        assertEquals(0, opens.size)
    }

    @Test fun noFooterOpenButtonForARelayReason() {
        chatBody = """{"turns":[],"more":false}"""
        show(closed.copy(messageReason = "relay"))
        compose.waitUntil(20_000) { textShown("The ASB message relay is not running on the PC.") }
        assertFalse(textShown("Open on PC"))
        assertEquals(0, opens.size)
    }

    @Test fun a304KeepsTheListAsItIsAndA200AfterItReplacesIt() {
        chatBody = textChat
        show()
        compose.waitUntil(20_000) { textShown("Answer one") }
        // The first call sent no tag; the next poll sends the tag of the 200 reply and takes the 304.
        chatNotModified = true
        compose.waitUntil(20_000) { chatIfNoneMatch.contains(chatEtag) }
        // Stay on the 304 for another poll: the turns stay, and no failure note appears.
        val held = chatCalls.get()
        compose.waitUntil(20_000) { chatCalls.get() > held }
        compose.waitForIdle()
        assertTrue(textShown("Ask one"))
        assertTrue(textShown("Answer one"))
        assertFalse(textShown(CHAT_FAILED))
        assertTrue(chatCalls.get() > held)
        // A 200 after a 304 replaces the list.
        chatNotModified = false
        chatBody = """{"turns":[""" +
            """{"role":"user","text":"Ask two","atMs":1,"cut":false},""" +
            """{"role":"assistant","text":"Answer two","atMs":2,"cut":false}],"more":false}"""
        compose.waitUntil(20_000) { textShown("Answer two") }
        assertFalse(textShown("Answer one"))
    }

    @Test fun theTopBarShowsTheMachineModelAndEffortInTheChatSubtitle() {
        chatBody = textChat
        show(row.copy(model = "claude-opus-5-5[1m]", effort = "max"))
        compose.waitUntil(20_000) { textShown("Answer one") }
        compose.onNodeWithText("the PC · Opus 5.5 · 1M · max").assertExists()
    }

    @Test fun aVoiceNoteGoesIntoTheDraftAndNeverSendsWhenThePcHasTranscribe() {
        transcribe = true
        chatBody = textChat
        Shadows.shadowOf(ApplicationProvider.getApplicationContext<Application>())
            .grantPermissions(Manifest.permission.RECORD_AUDIO)
        val audio = FakeVoiceAudio("Hello voice")
        show(audio = audio)
        compose.waitUntil(20_000) { descriptionShown("Voice input") }
        compose.onNodeWithContentDescription("Voice input").performClick()
        compose.waitUntil(20_000) { descriptionShown("Recording, 0 minutes 0 seconds") }
        assertFalse(descriptionShown("Recording"))
        compose.onNodeWithText("Stop").performClick()
        compose.waitUntil(20_000) { audio.transcribed }
        compose.onNode(hasSetTextAction()).assertTextContains("Hello voice", substring = true)
        compose.onNodeWithText("Send").assertIsEnabled()
        // The transcript went into the draft only: nothing was sent.
        assertEquals(0, messages.size)
        assertTrue(audio.started)
    }

    @Test fun afterNoSpeechTheNoteShowsAndTheMicStartsANewRecording() {
        transcribe = true
        chatBody = textChat
        Shadows.shadowOf(ApplicationProvider.getApplicationContext<Application>())
            .grantPermissions(Manifest.permission.RECORD_AUDIO)
        val audio = FakeVoiceAudio("")
        show(audio = audio)
        compose.waitUntil(20_000) { descriptionShown("Voice input") }
        compose.onNodeWithContentDescription("Voice input").performClick()
        compose.waitUntil(20_000) { descriptionShown("Recording, 0 minutes 0 seconds") }
        assertFalse(descriptionShown("Recording"))
        compose.onNodeWithText("Stop").performClick()
        compose.waitUntil(20_000) { compose.onAllNodesWithText(VOICE_NO_SPEECH).fetchSemanticsNodes().isNotEmpty() }
        compose.onNodeWithContentDescription("Voice input").performClick()
        compose.waitUntil(20_000) { descriptionShown("Recording, 0 minutes 0 seconds") }
        assertEquals(2, audio.starts)
        assertEquals(0, messages.size)
    }

    @Test fun aToolRunOpensWithThreeNamesAndClosesAgain() {
        chatTools = true
        chatBody = """{"turns":[""" +
            """{"role":"user","text":"Ask one","atMs":1,"cut":false},""" +
            """{"role":"tool","name":"Bash","label":"run the tests","state":"done","atMs":2},""" +
            """{"role":"tool","name":"Read","label":"read the notes","state":"done","atMs":3},""" +
            """{"role":"tool","name":"Edit","label":"Stopped editing the notes","state":"stopped","atMs":4},""" +
            """{"role":"assistant","text":"Answer one","atMs":5,"cut":false}],"more":false}"""
        show()
        // The hello offers tools, so the app asks its chat reads with tools=1.
        compose.waitUntil(20_000) { chatPaths.any { it.contains("tools=1") } }
        compose.waitUntil(20_000) { descriptionShown("3 tool calls, 1 stopped, collapsed") }
        compose.onNodeWithText("3 tool calls, 1 stopped", useUnmergedTree = true).assertExists()
        compose.onNode(hasContentDescription("Bash", substring = true)).assertDoesNotExist()
        compose.onNodeWithContentDescription("3 tool calls, 1 stopped, collapsed").performClick()
        compose.onNodeWithContentDescription("3 tool calls, 1 stopped, expanded").assertExists()
        compose.onNode(hasContentDescription("Bash", substring = true)).assertExists()
        compose.onNode(hasContentDescription("Read", substring = true)).assertExists()
        compose.onNodeWithContentDescription("Edit, Stopped editing the notes, stopped").assertExists()
        // Item L4: the name, the status word, and the label are one text.
        compose.onNodeWithText("Edit Stopped Stopped editing the notes", useUnmergedTree = true).assertExists()
        compose.onNodeWithContentDescription("3 tool calls, 1 stopped, expanded").performClick()
        compose.onNodeWithContentDescription("3 tool calls, 1 stopped, collapsed").assertExists()
        compose.onNode(hasContentDescription("Bash", substring = true)).assertDoesNotExist()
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
        compose.onNodeWithText("Send").assertIsNotEnabled()
        compose.onNodeWithContentDescription("Attach file").performClick()
        compose.onNodeWithText("Photo").performClick()
        assertEquals(AttachmentKind.Photo, pickedKind)
        compose.waitUntil(20_000) { textShown("photo.png, 12 B") }
        compose.onNodeWithText("Send").assertIsEnabled()
        compose.onNodeWithText("Send").performClick()
        compose.waitUntil(20_000) { messages.isNotEmpty() }

        assertEquals(1, uploads.size)
        assertEquals("POST", uploads[0].method)
        assertEquals("/phone/v1/files", uploads[0].path)
        assertEquals("photo.png", uploads[0].getHeader("X-ASB-File-Name"))
        assertEquals(fakePng.toList(), uploads[0].body.readByteArray().toList())

        assertEquals(1, messages.size)
        assertEquals("POST", messages[0].method)
        assertEquals("/phone/v1/threads/local_1/message", messages[0].path)
        val sent = AsbJson.parseToJsonElement(messages[0].body.readUtf8()) as JsonObject
        assertEquals("", sent["text"]!!.jsonPrimitive.content)
        assertEquals(listOf("00000000000000000000000000000001"), (sent["files"] as JsonArray).map { it.jsonPrimitive.content })
        // Sent clears the draft chip.
        compose.waitUntil(20_000) { !textShown("photo.png, 12 B") }
    }

    @Test fun attachButtonStaysHiddenWhenHelloFilesIsFalse() {
        files = false
        chatBody = textChat
        show(shown = row.copy(canAttach = true))
        compose.waitUntil(20_000) { textShown("Answer one") }
        assertFalse(descriptionShown("Attach file"))
    }

    @Test fun attachButtonStaysHiddenWhenRowCanAttachIsFalse() {
        files = true
        chatBody = textChat
        show(shown = row.copy(id = "m:bbbbbbbbbbbbbbbb:claude-desktop-code:1", canAttach = false))
        compose.waitUntil(20_000) { textShown("Answer one") }
        assertFalse(descriptionShown("Attach file"))
    }

    @Test fun failedUploadKeepsDraftAndChipsAndRetryReusesUploadedId() {
        files = true
        failUploadOnCall = 2
        chatBody = textChat
        val now = 1_000_000L
        show(
            shown = row.copy(canAttach = true),
            clock = { now },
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
        compose.waitUntil(20_000) { textShown("one.png, 10 B") && textShown("two.txt, 12 B") }

        compose.onNodeWithText("Send").performClick()
        compose.waitUntil(20_000) { textShown("Too many files. Try again in a minute.") }
        // First file uploaded, second failed -> draft and both chips stay, no message sent.
        assertEquals(2, uploads.size)
        assertEquals(0, messages.size)
        assertTrue(textShown("one.png, 10 B"))
        assertTrue(textShown("two.txt, 12 B"))
        compose.onNode(hasSetTextAction()).assertTextContains("Check both", substring = true)

        // Retry Send: reuses one.png's upload ID and uploads ONLY two.txt (3rd upload total).
        failUploadOnCall = 0
        compose.onNodeWithText("Send").performClick()
        compose.waitUntil(20_000) { messages.isNotEmpty() }
        assertEquals(3, uploads.size)
        assertEquals("two.txt", uploads[2].getHeader("X-ASB-File-Name"))
        val sent = AsbJson.parseToJsonElement(messages[0].body.readUtf8()) as JsonObject
        assertEquals("Check both", sent["text"]!!.jsonPrimitive.content)
        assertEquals(
            listOf("00000000000000000000000000000001", "00000000000000000000000000000003"),
            (sent["files"] as JsonArray).map { it.jsonPrimitive.content },
        )
    }

    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    @Test fun chatTurnShowsAttachmentChipsWithoutPcPath() {
        chatTools = true
        chatBody = """{"turns":[{"role":"peer","name":"Phone","text":"[Sent from the owner's phone (Pixel) through ASB.]",""" +
            """"atMs":1,"cut":false,"fromPhone":true,"attachments":[{"name":"shot.png","size":2048}]}],"more":false}"""
        show()
        compose.waitUntil(20_000) { textShown("shot.png, 2 KB") }
        compose.onNodeWithText("You, from the phone").assertExists()
        for (label in listOf(ATTACHMENTS_ON_PC, "shot.png, 2 KB")) {
            val node = compose.onNodeWithText(label, useUnmergedTree = true)
            val layouts = mutableListOf<TextLayoutResult>()
            node.performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(layouts) }
            assertEquals(12.sp, layouts.single().layoutInput.style.fontSize)
            assertFalse(SemanticsActions.OnClick in node.fetchSemanticsNode().config)
        }
    }

    @Test fun markdownTableRendersCellsWithoutSeparatorRowAndProviderLabelsShow() {
        chatBody = """{"turns":[{"role":"assistant","text":"| ColA | ColB |\n|:---|---:|\n| alpha | 42 |","atMs":1,"cut":false}],"more":false}"""
        show(shown = row.copy(provider = "codex"))
        compose.waitUntil(20_000) { textShown("alpha") }
        compose.onNodeWithText("Codex").assertExists()
        compose.onNodeWithText("ColA").assertExists()
        compose.onNodeWithText("ColB").assertExists()
        compose.onNodeWithText("42").assertExists()
        assertFalse(textShown("|:---|---:|"))
    }

    @Test fun emptyChatShowsNoMessagesYetAndFooterOpenShowsOnlyOnClosed() {
        chatBody = """{"turns":[],"more":false}"""
        val current = mutableStateOf(closed)
        compose.setContent {
            ChatScreen(api, "", current.value.id, current.value, listOf(current.value, mentionRow), onBack = {})
        }
        compose.waitUntil(20_000) { textShown(CHAT_EMPTY) }
        compose.onNodeWithText("Open the session on the PC to send a message.").assertExists()
        compose.onNodeWithText("Open on PC").assertExists()

        // A live row with canOpen = true shows No messages yet. and the composer, never Open on PC.
        compose.runOnIdle { current.value = row.copy(canOpen = true) }
        compose.waitUntil(20_000) { textShown(CHAT_EMPTY) && textShown("Send") }
        compose.onNodeWithText("Open on PC").assertDoesNotExist()
    }

    @Test fun mentionDismissButtonClosesListAndKeepsDraft() {
        chatBody = textChat
        show()
        compose.waitUntil(20_000) { textShown("Answer one") }
        compose.onNode(hasSetTextAction()).performTextInput("@Pix")
        compose.waitUntil(20_000) { descriptionShown("Dismiss suggestions") }
        compose.onNodeWithText("Tap a session to insert · 1 match").assertExists()
        val dismiss = compose.onNodeWithContentDescription("Dismiss suggestions")
        val bounds = dismiss.getUnclippedBoundsInRoot()
        assertEquals(48.dp, bounds.right - bounds.left)
        assertEquals(48.dp, bounds.bottom - bounds.top)
        dismiss.performClick()
        assertFalse(descriptionShown("Dismiss suggestions"))
        compose.onNode(hasSetTextAction()).assertTextContains("@Pix", substring = true)
    }

    @Test fun attachMenuShowsLimitsLineAndRunningToolShowsRunning() {
        files = true
        chatTools = true
        chatBody = """{"turns":[{"role":"tool","name":"Bash","label":"run tests","state":"running","atMs":1}],"more":false}"""
        show(shown = row.copy(canAttach = true))
        compose.waitUntil(20_000) { descriptionShown("Bash, run tests, running") && descriptionShown("Attach file") }
        compose.onNode(hasContentDescription("Bash, run tests, running")).assertExists()
        compose.onNodeWithContentDescription("Attach file").performClick()
        compose.onNodeWithText("Up to 4 files, 10 MiB each").assertExists()
    }

    @Test fun toolbarBackWhileRecordingStopsIntoTheDraftWithoutADialogAndDiscardStaysImmediate() {
        transcribe = true
        files = true
        chatBody = textChat
        Shadows.shadowOf(ApplicationProvider.getApplicationContext<Application>())
            .grantPermissions(Manifest.permission.RECORD_AUDIO)
        var backCalls = 0
        val audio = FakeVoiceAudio("Hello back")
        show(shown = row.copy(canAttach = true), audio = audio, onBack = { backCalls++ })
        compose.waitUntil(20_000) { textShown("Answer one") && descriptionShown("Voice input") && descriptionShown("Attach file") }
        compose.onNodeWithContentDescription("Attach file").assertIsEnabled()
        compose.onNodeWithContentDescription("Voice input").performClick()
        compose.waitUntil(20_000) { textShown("Recording") && descriptionShown(VOICE_RECORDING_STARTED) }
        // Item 14a/b/c: polite start announcement, non-live timer, hint line, and no regular composer actions while recording.
        val startNode = compose.onNodeWithContentDescription(VOICE_RECORDING_STARTED).fetchSemanticsNode()
        assertTrue(SemanticsProperties.LiveRegion in startNode.config)
        val timerNode = compose.onNodeWithContentDescription("Recording, 0 minutes 0 seconds").fetchSemanticsNode()
        assertFalse(SemanticsProperties.LiveRegion in timerNode.config)
        compose.onNodeWithText(VOICE_STOP_HINT).assertExists()
        compose.onNodeWithContentDescription("Attach file").assertDoesNotExist()
        compose.onNodeWithContentDescription("Voice input").assertDoesNotExist()
        compose.onNodeWithText("Send").assertDoesNotExist()
        val stop = compose.onNode(hasText("Stop") and hasClickAction()).getUnclippedBoundsInRoot()
        assertTrue(stop.bottom - stop.top >= 48.dp)

        // Discard ends the recording without transcribing or leaving.
        val discard = compose.onNode(hasText("Discard") and hasContentDescription("Discard recording"))
        val discardBounds = discard.getUnclippedBoundsInRoot()
        assertTrue(discardBounds.bottom - discardBounds.top >= 48.dp)
        discard.performClick()
        compose.waitUntil(20_000) { !textShown("Recording") }
        assertFalse(audio.transcribed)
        assertEquals(0, backCalls)
        compose.onNodeWithContentDescription("Attach file").assertIsEnabled()

        compose.onNodeWithContentDescription("Voice input").performClick()
        compose.waitUntil(20_000) { textShown("Recording") }
        // Addendum A: toolbar Back does what Stop does: the transcript goes into the draft, nothing is sent, the chat
        // stays open, and no confirmation dialog exists.
        compose.onNodeWithContentDescription(STOP_RECORDING_BACK).performClick()
        compose.waitUntil(20_000) { audio.transcribed }
        compose.onNode(hasSetTextAction()).assertTextContains("Hello back", substring = true)
        assertEquals(0, messages.size)
        assertEquals(0, backCalls)
        assertFalse(textShown("Recording"))
        compose.onNode(isDialog()).assertDoesNotExist()
        compose.onNodeWithContentDescription("Attach file").assertIsEnabled()

        // A second Back, with no recording active, leaves as before.
        compose.onNodeWithContentDescription("Back").performClick()
        compose.waitUntil(20_000) { backCalls == 1 }
        assertEquals(1, backCalls)
    }

    @Test fun sentStatusLineAppearsAboveTheActionRow() {
        chatBody = textChat
        show()
        compose.waitUntil(20_000) { textShown("Answer one") }
        compose.onNode(hasSetTextAction()).performTextInput("Hello status")
        compose.onNodeWithText("Send").performClick()
        compose.waitUntil(20_000) { textShown(MESSAGE_SENT) }
        val statusBounds = compose.onNodeWithText(MESSAGE_SENT).assertIsDisplayed().getUnclippedBoundsInRoot()
        val sendBounds = compose.onNodeWithText("Send").assertIsDisplayed().getUnclippedBoundsInRoot()
        assertTrue("Expected status (${statusBounds.bottom}) above Send (${sendBounds.top})",
            statusBounds.bottom <= sendBounds.top)
    }

    @Test fun jumpToLatestShowsWhenScrolledUpAndReturnsToTheEnd() {
        val turns = (1..30).joinToString(",") { n ->
            val role = if (n % 2 == 1) "user" else "assistant"
            """{"role":"$role","text":"Turn number $n","atMs":$n,"cut":false}"""
        }
        chatBody = """{"turns":[$turns],"more":false}"""
        show()
        compose.waitUntil(20_000) { textShown("Turn number 30") && !textShown(JUMP_TO_LATEST) }
        compose.onNodeWithText(JUMP_TO_LATEST).assertDoesNotExist()

        val listNode = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex))
        listNode.performScrollToIndex(0)
        compose.waitUntil(20_000) { textShown(JUMP_TO_LATEST) }
        val listBounds = listNode.getUnclippedBoundsInRoot()
        val jumpBounds = compose.onNodeWithText(JUMP_TO_LATEST).assertIsDisplayed().getUnclippedBoundsInRoot()
        assertTrue("Expected Jump to latest (${jumpBounds.top}) below transcript (${listBounds.bottom})",
            jumpBounds.top >= listBounds.bottom)

        compose.onNodeWithText(JUMP_TO_LATEST).performClick()
        compose.waitUntil(20_000) { textShown("Turn number 30") && !textShown(JUMP_TO_LATEST) }
        compose.onNodeWithText(JUMP_TO_LATEST).assertDoesNotExist()
    }

    @Test fun notLiveOpenableLocalRowShowsOpenFooterAndButton() {
        chatBody = textChat
        show(closed)
        compose.waitUntil(20_000) { textShown("Answer one") }
        compose.onNodeWithText("Open the session on the PC to send a message.").assertExists()
        compose.onNodeWithText("Open on PC").assertExists()
        compose.onNodeWithText("Read-only on the phone. Open this session on the PC to reply.").assertDoesNotExist()
    }

    @Test fun notLiveUnopenableLocalRowShowsReadOnlyWithoutOpenButton() {
        chatBody = textChat
        show(closed.copy(id = "codex:1", provider = "codex", surface = "cli", canOpen = false))
        compose.waitUntil(20_000) { textShown("Answer one") }
        compose.onNodeWithText("Read-only on the phone. Open this session on the PC to reply.").assertExists()
        compose.onNodeWithText("Open the session on the PC to send a message.").assertDoesNotExist()
        compose.onNodeWithText("Open on PC").assertDoesNotExist()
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
        compose.onNodeWithText("Col0").assertExists()
        compose.onNodeWithText("R0C0").assertExists()
        compose.onNodeWithText("Col7").assertExists()
        compose.onNodeWithText("R29C7").assertExists()
        assertFalse(textShown(separator))
        assertFalse(compose.onAllNodesWithText("|---|", substring = true).fetchSemanticsNodes().isNotEmpty())
        val listNode = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex))
        listNode.performScrollToIndex(0)
        listNode.performTouchInput { swipeLeft() }
        listNode.performTouchInput { swipeUp() }
        listNode.performTouchInput { swipeDown() }
        compose.waitForIdle()
        compose.onNodeWithText("Col0").assertExists()
        compose.onNodeWithText("R0C0").assertExists()
    }

    @Test fun tableInQuoteRendersAsGridAndTableInListItemRendersCleanly() {
        val markdown = "> | QA | QB |\\n> |:---|---:|\\n> | q1 | q2 |\\n\\n- | LA | LB |\\n  |---|---|\\n  | l1 | l2 |"
        chatBody = """{"turns":[{"role":"assistant","text":"$markdown","atMs":1,"cut":false}],"more":false}"""
        show()
        compose.waitUntil(20_000) { textShown("q1") }
        compose.onNodeWithText("QA").assertExists()
        compose.onNodeWithText("QB").assertExists()
        compose.onNodeWithText("q1").assertExists()
        compose.onNodeWithText("q2").assertExists()
        assertFalse(compose.onAllNodesWithText("|:---|---:|", substring = true).fetchSemanticsNodes().isNotEmpty())
        compose.onNodeWithText("| LA | LB |").assertExists()
        compose.onNodeWithText("  |---|---|\n  | l1 | l2 |").assertExists()
    }

    @Test fun nonPhonePeerTurnShowsPeerLabel() {
        chatBody = """{"turns":[{"role":"peer","name":"docs","text":"Checked the changelog","atMs":1,"cut":false}],"more":false}"""
        show()
        compose.waitUntil(20_000) { textShown("Checked the changelog") }
        compose.onNodeWithText("Peer · docs").assertExists()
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
        compose.onNode(hasSetTextAction()).performTextInput("Retry me")
        compose.onNodeWithText("Send").performClick()
        compose.waitUntil(20_000) { textShown(MESSAGE_FAILED) && textShown("Retry") }
        compose.onNodeWithText("Retry").performClick()
        compose.waitUntil(20_000) { messages.size == 2 && textShown(MESSAGE_SENT) }
        val first = requestBodyJson(messages[0])
        val second = requestBodyJson(messages[1])
        assertEquals(first["messageId"]!!.jsonPrimitive.content, second["messageId"]!!.jsonPrimitive.content)
        assertEquals("Retry me", first["text"]!!.jsonPrimitive.content)
        assertEquals("Retry me", second["text"]!!.jsonPrimitive.content)

        // Not-live refusal shows the rewritten not-live note.
        compose.onNode(hasSetTextAction()).performTextInput("Closed now")
        compose.onNodeWithText("Send").performClick()
        compose.waitUntil(20_000) { textShown(MESSAGE_REFUSED_NOT_LIVE) }
        compose.onNodeWithText(MESSAGE_REFUSED_NOT_LIVE).assertExists()
    }

    @Test fun notLiveRefusalShowsOpenOnPcWhenOpenableAndKeepsDraftAndMessageId() {
        chatBody = textChat
        var attempt = 0
        messageResponse = {
            attempt++
            if (attempt == 1) MockResponse().setResponseCode(409)
                .setBody("""{"error":"Open the session on the PC to send a message."}""")
            else MockResponse().setBody("""{"sent":true}""")
        }
        show(shown = row.copy(canOpen = true))
        compose.waitUntil(20_000) { textShown("Answer one") }
        compose.onNode(hasSetTextAction()).performTextInput("Keep this draft")
        compose.onNodeWithText("Send").performClick()
        compose.waitUntil(20_000) { textShown(MESSAGE_REFUSED_NOT_LIVE) && textShown(OPEN_ON_PC) }

        compose.onNodeWithText(OPEN_ON_PC).performClick()
        compose.waitUntil(20_000) { textShown("Opened on the PC") }
        assertEquals(1, opens.size)
        assertEquals("/phone/v1/threads/local_1/open", opens[0].path)
        compose.onNode(hasSetTextAction()).assertTextContains("Keep this draft", substring = true)

        compose.onNodeWithText("Send").performClick()
        compose.waitUntil(20_000) { messages.size == 2 && textShown(MESSAGE_SENT) }
        val first = requestBodyJson(messages[0])
        val second = requestBodyJson(messages[1])
        assertEquals(first["messageId"]!!.jsonPrimitive.content, second["messageId"]!!.jsonPrimitive.content)
        assertEquals("Keep this draft", second["text"]!!.jsonPrimitive.content)
    }

    @Test fun tallCodeBlockFoldsToTenLinesAndTogglesAllLines() {
        val code = (1..30).joinToString("\\n") { "line_$it()" }
        chatBody = """{"turns":[{"role":"assistant","text":"```kotlin\n$code\n```","atMs":1,"cut":false}],"more":false}"""
        show()
        compose.waitUntil(20_000) { textShown("Show all 30 lines") }
        compose.onNode(hasText("line_10()", substring = true)).assertExists()
        assertFalse(compose.onAllNodes(hasText("line_30()", substring = true)).fetchSemanticsNodes().isNotEmpty())

        compose.onNodeWithText("Show all 30 lines").performClick()
        compose.waitUntil(20_000) { textShown("Show fewer lines") }
        compose.onNode(hasText("line_30()", substring = true)).assertExists()

        val listNode = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex))
        repeat(3) { listNode.performTouchInput { swipeUp() } }
        compose.onNodeWithText("Show fewer lines").assertIsDisplayed().performClick()
        compose.waitUntil(20_000) { textShown("Show all 30 lines") }
        assertFalse(compose.onAllNodes(hasText("line_30()", substring = true)).fetchSemanticsNodes().isNotEmpty())
    }

    @Test fun failedToolRowShowsFailedWordAndDraftLimitAnnouncesOnce() {
        chatTools = true
        chatBody = """{"turns":[{"role":"tool","name":"Bash","label":"run tests","state":"failed","atMs":1}],"more":false}"""
        show()
        compose.waitUntil(20_000) { descriptionShown("Bash, run tests, failed") }
        compose.onNode(hasContentDescription("Bash, run tests, failed")).assertExists()

        // Typing up to MESSAGE_LIMIT shows the limit counter and mounts the polite announcement without making the counter live.
        compose.onNode(hasSetTextAction()).performTextInput("a".repeat(MESSAGE_LIMIT))
        compose.waitUntil(20_000) { textShown("4,000 / 4,000 · Limit reached") }
        val counterNode = compose.onNodeWithText("4,000 / 4,000 · Limit reached").fetchSemanticsNode()
        assertFalse(SemanticsProperties.LiveRegion in counterNode.config)
        val announceNode = compose.onNodeWithContentDescription(DRAFT_LIMIT_ANNOUNCEMENT).fetchSemanticsNode()
        assertTrue(SemanticsProperties.LiveRegion in announceNode.config)
    }

    @Test fun jumpToLatestHidesForMentionsAndRecordingAndShowsNewReplyWhenScrolledUp() {
        transcribe = true
        Shadows.shadowOf(ApplicationProvider.getApplicationContext<Application>())
            .grantPermissions(Manifest.permission.RECORD_AUDIO)
        val turns = (1..30).joinToString(",") { n ->
            val role = if (n % 2 == 1) "user" else "assistant"
            """{"role":"$role","text":"Turn number $n","atMs":$n,"cut":false}"""
        }
        chatBody = """{"turns":[$turns],"more":false}"""
        val audio = FakeVoiceAudio("ignored")
        show(audio = audio)
        compose.waitUntil(20_000) { textShown("Turn number 30") && !textShown(JUMP_TO_LATEST) }

        val listNode = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex))
        listNode.performScrollToIndex(0)
        compose.waitUntil(20_000) { textShown(JUMP_TO_LATEST) }

        // Opening mention list hides Jump to latest; dismissing restores it.
        compose.onNode(hasSetTextAction()).performTextInput("@Pix")
        compose.waitUntil(20_000) { descriptionShown("Dismiss suggestions") && !textShown(JUMP_TO_LATEST) }
        compose.onNodeWithContentDescription("Dismiss suggestions").performClick()
        compose.waitUntil(20_000) { textShown(JUMP_TO_LATEST) }

        // Recording hides Jump to latest; cancelling restores it.
        compose.onNodeWithContentDescription("Voice input").performClick()
        compose.waitUntil(20_000) { textShown("Recording") && !textShown(JUMP_TO_LATEST) }
        compose.onNodeWithContentDescription("Discard recording").performClick()
        compose.waitUntil(20_000) { textShown(JUMP_TO_LATEST) }

        // A new reply arriving on the next poll changes the pill to "New reply · Jump to latest" without moving the reader.
        chatBody = """{"turns":[$turns,{"role":"assistant","text":"Fresh reply 31","atMs":31,"cut":false}],"more":false}"""
        compose.waitUntil(20_000) { textShown(JUMP_TO_LATEST_NEW_REPLY) }
        val newReplyNode = compose.onNodeWithText(JUMP_TO_LATEST_NEW_REPLY).fetchSemanticsNode()
        assertTrue(SemanticsProperties.LiveRegion in newReplyNode.config)
        compose.onNodeWithText(JUMP_TO_LATEST_NEW_REPLY).performClick()
        compose.waitUntil(20_000) { textShown("Fresh reply 31") && !textShown(JUMP_TO_LATEST_NEW_REPLY) }
    }

    @Test fun topBarOffersOpenForLocalRowsAndShowsTheResultWithoutASendError() {
        chatBody = textChat
        show(row.copy(canOpen = true))
        val open = compose.onNodeWithContentDescription(OPEN_ON_PC)
        val bounds = open.getUnclippedBoundsInRoot()
        assertEquals(48.dp, bounds.right - bounds.left)
        assertEquals(48.dp, bounds.bottom - bounds.top)
        open.performClick()
        compose.waitUntil(20_000) { textShown("Opened on the PC") }
        assertEquals("/phone/v1/threads/local_1/open", opens.single().path)
        assertEquals(0, messages.size)
    }

    @Test fun toolbarTraversalGroupPrecedesTheTranscriptGroup() {
        chatBody = textChat
        show(row.copy(canOpen = true))
        compose.waitUntil(20_000) { textShown("Answer one") && textShown("the PC") }
        val topMatcher = SemanticsMatcher.expectValue(SemanticsProperties.TraversalIndex, -1f) and
            SemanticsMatcher.expectValue(SemanticsProperties.IsTraversalGroup, true)
        val top = compose.onNode(topMatcher, useUnmergedTree = true).fetchSemanticsNode()
        val barNodes = listOf(compose.onNodeWithContentDescription("Back"), compose.onNodeWithText(row.title),
            compose.onNodeWithText("the PC"), compose.onNodeWithContentDescription(OPEN_ON_PC))
        val transcript = compose.onNodeWithText("Answer one").fetchSemanticsNode()
        val body = generateSequence(transcript.parent) { it.parent }.last {
            it.config.getOrElse(SemanticsProperties.IsTraversalGroup) { false }
        }
        for (item in barNodes) {
            assertTrue(generateSequence(item.fetchSemanticsNode().parent) { it.parent }.any { it.id == top.id })
        }
        assertTrue(body.id != top.id)
        assertEquals(top.parent?.id, body.parent?.id)
        assertTrue(top.config[SemanticsProperties.TraversalIndex] < body.config.getOrElse(SemanticsProperties.TraversalIndex) { 0f })
    }

    @Test fun androidMessageFieldExposesTheDraftAsEditableText() {
        val app = ApplicationProvider.getApplicationContext<Application>()
        Shadows.shadowOf(app.getSystemService(AccessibilityManager::class.java)).setEnabled(true)
        lateinit var view: View
        compose.setContent {
            view = LocalView.current
            ChatScreen(api, "", row.id, row, listOf(row), onBack = {})
        }
        val field = compose.onNode(hasSetTextAction())
        fun assertEditableText(expected: String) {
            val id = field.fetchSemanticsNode().id
            compose.runOnIdle {
                val info = checkNotNull(view.accessibilityNodeProvider.createAccessibilityNodeInfo(id))
                assertTrue(info.isEditable)
                assertEquals(expected, info.text?.toString())
                assertNull(info.contentDescription)
            }
        }
        compose.onNodeWithText("Message", useUnmergedTree = true).assertExists()
        assertEditableText("")
        field.performTextInput("Typed draft")
        assertEditableText("Typed draft")
    }

    @Test fun longPasteKeepsTheDraftAndPreventsSendingUntilShortened() {
        show()
        val field = compose.onNode(hasSetTextAction(), useUnmergedTree = true)
        field.performClick()
        compose.onNodeWithText("Message", useUnmergedTree = true).assertExists()
        compose.onNodeWithText("Type @ to mention a session", useUnmergedTree = true).assertExists()
        val draft = "a".repeat(MESSAGE_LIMIT + 1)
        field.performTextInput(draft)
        field.assertTextContains(draft)
        val warning = compose.onNodeWithText(DRAFT_OVER_LIMIT_NOTICE).fetchSemanticsNode()
        assertEquals(LiveRegionMode.Polite, warning.config[SemanticsProperties.LiveRegion])
        val counter = compose.onNodeWithText("4,001 / 4,000").fetchSemanticsNode()
        assertFalse(SemanticsProperties.LiveRegion in counter.config)
        compose.onNodeWithText(DRAFT_CUT_NOTICE).assertDoesNotExist()
        compose.onNodeWithText("Send").assertIsNotEnabled()
        assertTrue(messages.isEmpty())
        field.performTextInput("b")
        assertEquals(warning.id, compose.onNodeWithText(DRAFT_OVER_LIMIT_NOTICE).fetchSemanticsNode().id)
        compose.onNodeWithText("4,002 / 4,000").assertExists()
        field.performTextReplacement("Shorter draft")
        compose.onNodeWithText(DRAFT_OVER_LIMIT_NOTICE).assertDoesNotExist()
        compose.onNodeWithText("Send").assertIsEnabled().performClick()
        compose.waitUntil(20_000) { messages.size == 1 }
        assertEquals("Shorter draft", requestText(messages.single()))
    }

    @Test fun pasteAboveTheHardLimitShowsTheCutNoticeAndCounter() {
        show()
        val field = compose.onNode(hasSetTextAction())
        val kept = "x".repeat(DRAFT_LIMIT)
        field.performTextInput(kept + "extra")
        field.assertTextContains(kept)
        assertEquals(LiveRegionMode.Polite,
            compose.onNodeWithText(DRAFT_CUT_NOTICE).fetchSemanticsNode().config[SemanticsProperties.LiveRegion])
        compose.onNodeWithText("20,000 / 4,000").assertExists()
        compose.onNodeWithText(DRAFT_OVER_LIMIT_NOTICE).assertExists()
        compose.onNodeWithText("Send").assertIsNotEnabled()
        field.performTextReplacement("Shorter draft")
        compose.onNodeWithText(DRAFT_CUT_NOTICE).assertDoesNotExist()
    }

    @Test fun refreshFailureKeepsTheDraftEditableAndShowsTheNoteAboveSend() {
        chatTools = true
        chatBody = """{"turns":[{"role":"assistant","text":"Answer one","atMs":1,"cut":false},{"role":"tool","name":"Bash","label":"run tests","state":"running","atMs":2}],"more":false}"""
        show()
        compose.waitUntil(20_000) { descriptionShown("Bash, run tests, running") }
        compose.onNodeWithText("Bash Running run tests", useUnmergedTree = true).assertExists()
        compose.onNodeWithContentDescription("Tool description, collapsed").assertDoesNotExist()
        compose.onNode(hasSetTextAction()).performTextInput("Draft")
        failChat = true
        compose.waitUntil(20_000) { textShown(CHAT_CANNOT_REACH_PC) }
        compose.onNode(hasSetTextAction()).assertIsEnabled().assertTextContains("Draft", substring = true)
        val note = compose.onNodeWithText(CHAT_CANNOT_REACH_PC).getUnclippedBoundsInRoot()
        val send = compose.onNodeWithText("Send").getUnclippedBoundsInRoot()
        assertTrue(note.bottom < send.top)
        compose.onNodeWithText("Answer one").assertExists()
        compose.onNodeWithText("Bash Last seen running run tests", useUnmergedTree = true).assertExists()
        compose.onNodeWithContentDescription("Bash, run tests, Last seen running").assertExists()
        failChat = false
        compose.waitUntil(20_000) { descriptionShown("Bash, run tests, running") }
        compose.onNodeWithText("Bash Running run tests", useUnmergedTree = true).assertExists()
    }

    @Test fun transcriptInsetsAndSpeakerDividerKeepTheNewSpacing() {
        chatBody = textChat
        show()
        compose.waitUntil(20_000) { textShown("Answer one") }
        val list = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex)).getUnclippedBoundsInRoot()
        val owner = compose.onNodeWithText("Ask one").getUnclippedBoundsInRoot()
        val assistant = compose.onNodeWithText("Answer one").getUnclippedBoundsInRoot()
        for (turn in listOf(owner, assistant)) {
            assertEquals(12.dp, turn.left - list.left)
            assertEquals(12.dp, list.right - turn.right)
        }
        // Item spacing, then 6 dp above the 1 dp divider and 10 dp below it.
        assertEquals(27.dp, assistant.top - owner.bottom)
    }

    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    @Test fun headingHasSemanticsAndTheScrollThumbsSitOnOppositeSides() {
        val chunk = "wide".repeat(45)
        val markdown = "# Header\\n\\n```\\n$chunk\\n```\\n\\n| $chunk | $chunk | $chunk |\\n|---|---|---|"
        chatBody = """{"turns":[{"role":"assistant","text":"$markdown","atMs":1,"cut":false}],"more":false}"""
        show()
        compose.waitUntil(20_000) {
            compose.onAllNodesWithTag("chat-scroll-thumb", useUnmergedTree = true).fetchSemanticsNodes().size == 2
        }
        compose.onNode(hasText("Header") and SemanticsMatcher.keyIsDefined(SemanticsProperties.Heading)).assertExists()
        val horizontal = compose.onAllNodes(SemanticsMatcher.keyIsDefined(SemanticsProperties.HorizontalScrollAxisRange),
            useUnmergedTree = true)
        val code = horizontal[0].getUnclippedBoundsInRoot()
        val table = horizontal[1].getUnclippedBoundsInRoot()
        assertTrue(code.bottom - code.top >= 48.dp)
        val thumbs = compose.onAllNodesWithTag("chat-scroll-thumb", useUnmergedTree = true)
        assertTrue(thumbs[0].getUnclippedBoundsInRoot().top >= code.bottom)
        val tableThumb = thumbs[1].getUnclippedBoundsInRoot()
        // The usual 10 dp block gap is followed by the table's 12 dp inset.
        assertEquals(26.dp, tableThumb.top - thumbs[0].getUnclippedBoundsInRoot().bottom)
        assertEquals(4.dp, table.top - tableThumb.bottom)
    }

    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    @Test fun proseKeepsItsMonospaceSizeAndTheNarrowTableAddsNoGap() {
        chatBody = """{"turns":[{"role":"assistant","text":"A paragraph\n\n| A | B |\n|---|---|","atMs":1,"cut":false}],"more":false}"""
        show()
        compose.waitUntil(20_000) { textShown("A paragraph") }
        val paragraph = compose.onNodeWithText("A paragraph", useUnmergedTree = true)
        val layouts = mutableListOf<TextLayoutResult>()
        paragraph.performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(layouts) }
        val style = layouts.single().layoutInput.style
        assertEquals(FontFamily.Monospace, style.fontFamily)
        assertEquals(0.sp, style.letterSpacing)
        assertEquals(14.sp, style.fontSize)
        assertEquals(22.sp, style.lineHeight)
        compose.onAllNodesWithTag("chat-scroll-thumb", useUnmergedTree = true).assertCountEquals(0)
        val table = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsProperties.HorizontalScrollAxisRange),
            useUnmergedTree = true).getUnclippedBoundsInRoot()
        assertEquals(10.dp, table.top - paragraph.getUnclippedBoundsInRoot().bottom)
    }

    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    @Test fun stoppedToolDescriptionWrapsToTwoLinesAndExpandsOnRequest() {
        chatTools = true
        val detail = "Long description ".repeat(20).trim()
        chatBody = """{"turns":[{"role":"tool","name":"Read","label":"$detail","state":"stopped","atMs":1}],"more":false}"""
        show()
        compose.waitUntil(20_000) { descriptionShown("Read, $detail, stopped") }
        val layouts = mutableListOf<TextLayoutResult>()
        // Item L4: the name, the status word, and the label are one text that wraps at the full row width.
        val description = compose.onNodeWithText("Read Stopped $detail", useUnmergedTree = true)
        description.performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(layouts) }
        assertEquals(2, layouts.single().lineCount)
        assertTrue(layouts.single().isLineEllipsized(1))
        val style = layouts.single().layoutInput.style
        assertEquals(18.sp, style.lineHeight)
        assertEquals(0.sp, style.letterSpacing)
        // Item L1: 2 lines at 18 sp, not the 24 sp default.
        val text = description.getUnclippedBoundsInRoot()
        assertTrue("Expected at most 38 dp, got ${text.bottom - text.top}", text.bottom - text.top <= 38.dp)
        // Item L4: the arrow is the last child of the top row, so the row is 48 dp high, not 96 dp.
        val expand = compose.onNodeWithContentDescription("Tool description, collapsed")
        val bounds = expand.getUnclippedBoundsInRoot()
        assertEquals(48.dp, bounds.right - bounds.left)
        assertEquals(48.dp, bounds.bottom - bounds.top)
        assertEquals(text.top, bounds.top)
        assertTrue(text.right <= bounds.left)
        expand.performClick()
        layouts.clear()
        description.performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(layouts) }
        assertTrue(layouts.single().lineCount > 2)
        assertFalse(layouts.single().hasVisualOverflow)
        compose.onNodeWithContentDescription("Tool description, expanded").performClick()
        expand.assertExists()
    }

    @Test fun aSentMessageScrollsToTheNewPhoneTurnButAFailedOneKeepsTheReaderInPlace() {
        val turns = (1..30).joinToString(",") { n ->
            val role = if (n % 2 == 1) "user" else "assistant"
            """{"role":"$role","text":"Turn number $n","atMs":$n,"cut":false}"""
        }
        chatBody = """{"turns":[$turns],"more":false}"""
        var attempt = 0
        messageResponse = {
            attempt++
            if (attempt == 1) MockResponse().setResponseCode(500).setBody("{}") else MockResponse().setBody("""{"sent":true}""")
        }
        show()
        compose.waitUntil(20_000) { textShown("Turn number 30") && !textShown(JUMP_TO_LATEST) }
        compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex)).performScrollToIndex(0)
        compose.waitUntil(20_000) { textShown(JUMP_TO_LATEST) }
        compose.onNode(hasSetTextAction()).performTextInput("Phone hello")
        compose.onNodeWithText("Send").performClick()
        compose.waitUntil(20_000) { textShown(MESSAGE_FAILED) && textShown("Retry") }
        // Item L5: Failed keeps the draft and the reader where they were.
        compose.onNodeWithText(JUMP_TO_LATEST).assertIsDisplayed()
        compose.onNodeWithText("Turn number 1").assertIsDisplayed()
        chatBody = """{"turns":[$turns,{"role":"peer","name":"Phone","text":"[Sent from the owner's phone (Pixel) through ASB.]\nPhone hello",""" +
            """"atMs":31,"cut":false,"fromPhone":true}],"more":false}"""
        compose.onNodeWithText("Retry").performClick()
        // Sent: the list goes to the end, and the next read follows the new phone turn.
        compose.waitUntil(20_000) { textShown(MESSAGE_SENT) && textShown("Phone hello") && !textShown(JUMP_TO_LATEST) }
        compose.onNodeWithText("Phone hello").assertIsDisplayed()
        compose.onNodeWithText(JUMP_TO_LATEST).assertDoesNotExist()
    }

    @Test fun clippedMentionCannotBePickedUntilFullyVisible() {
        var picked: MentionItem? = null
        val items = List(8) { MentionItem("Session $it", "Provider", "", "ref-$it", 0, false) }
        compose.setContent {
            MentionList(Mention(start = 0, items = items), activityColors(), { picked = it }, imeVisible = true)
        }
        val scroll = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsProperties.VerticalScrollAxisRange))
        val halfRow = with(compose.density) { 24.dp.toPx() }
        scroll.performSemanticsAction(SemanticsActions.ScrollBy) { it(0f, halfRow) }
        compose.waitUntil { scroll.fetchSemanticsNode().config[SemanticsProperties.VerticalScrollAxisRange].value() >= halfRow }
        compose.onNodeWithContentDescription("Session 0").assertDoesNotExist()
        compose.onNodeWithContentDescription("Session 3").assertDoesNotExist()
        scroll.performTouchInput { click(Offset(center.x, halfRow / 2)) }
        assertEquals(null, picked)
        scroll.performSemanticsAction(SemanticsActions.ScrollBy) { it(0f, -2 * halfRow) }
        compose.waitUntil(5_000) { descriptionShown("Session 0") }
        val fullyVisible = compose.onNodeWithContentDescription("Session 0")
        val bounds = fullyVisible.getUnclippedBoundsInRoot()
        assertTrue(bounds.bottom - bounds.top >= 48.dp)
        fullyVisible.performClick()
        assertEquals(items[0], picked)
    }

    @Test fun transcriptStaysAtEndDuringViewportAndDraftGrowthButDoesNotMoveAReader() {
        val turns = (1..30).joinToString(",") { n ->
            """{"role":"assistant","text":"Turn number $n","atMs":$n,"cut":false}"""
        }
        chatBody = """{"turns":[$turns],"more":false}"""
        val height = mutableStateOf(440.dp)
        compose.setContent {
            Box(Modifier.height(height.value)) {
                ChatScreen(api, "", row.id, row, emptyList(), onBack = {})
            }
        }
        compose.waitUntil(20_000) { textShown("Turn number 30") && !textShown(JUMP_TO_LATEST) }
        compose.runOnIdle { height.value = 350.dp }
        compose.onNodeWithText("Turn number 30").assertIsDisplayed()
        compose.onNodeWithText(JUMP_TO_LATEST).assertDoesNotExist()
        val field = compose.onNode(hasSetTextAction())
        field.performTextInput("Draft line\n".repeat(4))
        compose.onNodeWithText("Turn number 30").assertIsDisplayed()
        compose.onNodeWithText(JUMP_TO_LATEST).assertDoesNotExist()
        val list = compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.ScrollToIndex))
        list.performScrollToIndex(6)
        compose.waitUntil(20_000) { textShown(JUMP_TO_LATEST) }
        val turn = compose.onNodeWithText("Turn number 7")
        val top = turn.getUnclippedBoundsInRoot().top
        field.performTextReplacement("Draft line\n".repeat(5))
        assertEquals(top, turn.getUnclippedBoundsInRoot().top)
        compose.onNodeWithText(JUMP_TO_LATEST).assertIsDisplayed()
    }

    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    @Test fun composerSecondaryLinesShareOneSizeAndTheOverLimitNoticeStaysCompact() {
        // A narrow screen wraps the notice to 2 lines, as the 384 dp phone does with its wider font.
        compose.setContent { Box(Modifier.width(240.dp)) { ChatScreen(api, "", row.id, row, listOf(row), onBack = {}) } }
        compose.onNode(hasSetTextAction()).performTextInput("a".repeat(MESSAGE_LIMIT + 1))
        // Item L1: 12 sp with an 18 sp line height and no extra tracking, not the 24 sp default line height.
        for (label in listOf(DRAFT_OVER_LIMIT_NOTICE, "4,001 / 4,000")) {
            val layouts = mutableListOf<TextLayoutResult>()
            compose.onNodeWithText(label, useUnmergedTree = true)
                .performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(layouts) }
            val style = layouts.single().layoutInput.style
            assertEquals(12.sp, style.fontSize)
            assertEquals(18.sp, style.lineHeight)
            assertEquals(0.sp, style.letterSpacing)
        }
        // Item L1 (round 8): the shorter notice fits one line, with no orphan word on a second line.
        val notice = compose.onNodeWithText(DRAFT_OVER_LIMIT_NOTICE, useUnmergedTree = true)
        val layouts = mutableListOf<TextLayoutResult>()
        notice.performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(layouts) }
        assertEquals("width ${layouts.single().multiParagraph.width}", 1, layouts.single().lineCount)
        val bounds = notice.getUnclippedBoundsInRoot()
        assertTrue("Expected at most 20 dp, got ${bounds.bottom - bounds.top}", bounds.bottom - bounds.top <= 20.dp)
    }

    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    @Config(qualifiers = "w384dp-h800dp")
    @Test fun theMentionHeaderAndSubtitlesUseTwelveSpWithACompactLineHeight() {
        val now = System.currentTimeMillis()
        val items = List(8) { MentionItem("Session $it", "Claude Desktop Code", "", "ref-$it", now - 46 * 60_000L, false) }
        compose.setContent {
            // The composer width on a 384 dp phone: the header gets 284 dp beside its dismiss button.
            Box(Modifier.width(352.dp)) { MentionList(Mention(start = 0, items = items, total = 12), activityColors(), {}) }
        }
        val header = compose.onNodeWithText("Tap a session to insert · 8 of 12 matches, type more to narrow", useUnmergedTree = true)
        val subtitle = compose.onAllNodesWithText("Claude Desktop Code · 46m ago", useUnmergedTree = true)[0]
        // Item L1 (round 8): 12 sp with an 18 sp line height and no extra tracking, not 11 sp on the 24 sp default.
        val headerLayouts = mutableListOf<TextLayoutResult>()
        header.performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(headerLayouts) }
        val subtitleLayouts = mutableListOf<TextLayoutResult>()
        subtitle.performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(subtitleLayouts) }
        for (layout in listOf(headerLayouts.single(), subtitleLayouts.single())) {
            assertEquals(12.sp, layout.layoutInput.style.fontSize)
            assertEquals(18.sp, layout.layoutInput.style.lineHeight)
            assertEquals(0.sp, layout.layoutInput.style.letterSpacing)
        }
        assertEquals("width ${headerLayouts.single().multiParagraph.width}", 2, headerLayouts.single().lineCount)
        val bounds = header.getUnclippedBoundsInRoot()
        assertTrue("Expected at most 38 dp, got ${bounds.bottom - bounds.top}", bounds.bottom - bounds.top <= 38.dp)
        // A 29-character subtitle stays whole on one line.
        assertEquals(29, "Claude Desktop Code · 46m ago".length)
        assertEquals(1, subtitleLayouts.single().lineCount)
        assertFalse(subtitleLayouts.single().isLineEllipsized(0))
    }

    @Test fun aNotConfirmedReplyReadsTheChatAtOnceButARefusalDoesNot() {
        chatBody = textChat
        var attempt = 0
        messageResponse = {
            attempt++
            if (attempt == 1) MockResponse().setResponseCode(409).setBody("""{"error":"Cannot send now."}""")
            else MockResponse().setResponseCode(500).setBody("{}")
        }
        // The regular poll comes CHAT_POLL_MS after a read; every check below ends before the first one.
        val start = compose.mainClock.currentTime
        show()
        compose.waitUntil(20_000) { textShown("Answer one") }
        compose.onNode(hasSetTextAction()).performTextInput("Refuse me")
        compose.onNodeWithText("Send").performClick()
        compose.waitUntil(20_000) { textShown("Cannot send now.") }
        // Item L5 (round 8): a refusal reads nothing more, also not within the 2 s that a refresh would take.
        val refused = chatCalls.get()
        val refusedAt = compose.mainClock.currentTime
        compose.waitUntil(20_000) { compose.mainClock.currentTime >= refusedAt + 2_100 }
        assertEquals(refused, chatCalls.get())
        compose.onNodeWithText("Send").performClick()
        compose.waitUntil(20_000) { textShown(MESSAGE_FAILED) }
        // A not-confirmed reply reads the chat at once, so a message that arrived shows Sent without the 5 s wait.
        compose.waitUntil(20_000) { chatCalls.get() > refused }
        val readAt = compose.mainClock.currentTime
        assertTrue("Read at ${readAt - start} ms", readAt - start < CHAT_POLL_MS)
        assertTrue(textShown("Retry"))
        compose.onNode(hasSetTextAction()).assertTextContains("Refuse me", substring = true)
        assertEquals(2, messages.size)
    }

    @Test fun aRecordingAfterASentReplyClearsTheSentLine() {
        transcribe = true
        chatBody = textChat
        Shadows.shadowOf(ApplicationProvider.getApplicationContext<Application>())
            .grantPermissions(Manifest.permission.RECORD_AUDIO)
        show(audio = FakeVoiceAudio("ignored"))
        compose.waitUntil(20_000) { textShown("Answer one") && descriptionShown("Voice input") }
        compose.onNode(hasSetTextAction()).performTextInput("Hello status")
        compose.onNodeWithText("Send").performClick()
        compose.waitUntil(20_000) { textShown(MESSAGE_SENT) }
        compose.onNodeWithContentDescription("Voice input").performClick()
        compose.waitUntil(20_000) { descriptionShown("Discard recording") }
        // Item L5/L7 (round 8): the Sent line of the last send does not stand next to the new recording.
        assertFalse(textShown(MESSAGE_SENT))
        compose.onNodeWithText(VOICE_STOP_HINT).assertExists()
    }

    @Test fun theRecordingDotGrowsWithTheMicLevelAndTheRowDoesNotMove() {
        transcribe = true
        chatBody = textChat
        Shadows.shadowOf(ApplicationProvider.getApplicationContext<Application>())
            .grantPermissions(Manifest.permission.RECORD_AUDIO)
        val audio = FakeVoiceAudio("ignored")
        show(audio = audio, clock = { 1_000L })
        compose.waitUntil(20_000) { textShown("Answer one") && descriptionShown("Voice input") }
        compose.onNodeWithContentDescription("Voice input").performClick()
        compose.waitUntil(20_000) { descriptionShown("Discard recording") }
        val dot = compose.onNodeWithTag("voice-level-dot", useUnmergedTree = true)
        fun dotSize() = dot.getUnclippedBoundsInRoot().let { it.right - it.left }
        fun others() = listOf(
            compose.onNodeWithContentDescription("Discard recording"),
            compose.onNodeWithText("Recording", useUnmergedTree = true),
            compose.onNodeWithText("0:00", useUnmergedTree = true),
            compose.onNode(hasText("Stop") and hasClickAction()),
        ).map { it.getUnclippedBoundsInRoot() }
        // Item L7 (round 8): silence is the 10 dp dot, the loudest input the 16 dp dot, in a box that keeps the row still.
        compose.waitForIdle()
        assertEquals(10f, dotSize().value, 0.5f)
        val before = others()
        audio.micLevel = 32_767
        compose.waitUntil(20_000) { kotlin.math.abs(dotSize().value - 16f) <= 0.5f }
        assertEquals(before, others())
        audio.micLevel = 0
        compose.waitUntil(20_000) { kotlin.math.abs(dotSize().value - 10f) <= 0.5f }
        // The timer keeps its whole-second speech and no live region.
        val timer = compose.onNodeWithContentDescription("Recording, 0 minutes 0 seconds").fetchSemanticsNode()
        assertFalse(SemanticsProperties.LiveRegion in timer.config)
    }

    @Test fun aCutTurnEndsWithTheRestOnThePcLineInItsOwnTurn() {
        chatBody = """{"turns":[""" +
            """{"role":"assistant","text":"Whole answer","atMs":1,"cut":false},""" +
            """{"role":"assistant","text":"Cut answer kno…","atMs":2,"cut":true}],"more":false}"""
        show()
        compose.waitUntil(20_000) { textShown("Cut answer kno…") }
        // Item L2: one muted line, only on the cut turn, read by TalkBack with that turn.
        compose.onAllNodesWithText(CHAT_TURN_CUT, useUnmergedTree = true).assertCountEquals(1)
        compose.onNode(hasText("Cut answer kno…") and hasText(CHAT_TURN_CUT)).assertExists()
        compose.onNode(hasText("Whole answer") and hasText(CHAT_TURN_CUT)).assertDoesNotExist()
        val line = compose.onNodeWithText(CHAT_TURN_CUT, useUnmergedTree = true)
        val layouts = mutableListOf<TextLayoutResult>()
        line.performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(layouts) }
        val style = layouts.single().layoutInput.style
        assertEquals(12.sp, style.fontSize)
        assertEquals(18.sp, style.lineHeight)
        assertEquals(0.sp, style.letterSpacing)
        assertTrue(line.getUnclippedBoundsInRoot().top >=
            compose.onNodeWithText("Cut answer kno…", useUnmergedTree = true).getUnclippedBoundsInRoot().bottom + 4.dp)
    }

    @Test fun aClosedRunKeepsOnlyItsFailedRowInView() {
        chatTools = true
        val tools = listOf("Read" to "done", "Grep" to "done", "Edit" to "done", "Glob" to "done", "Write" to "done",
            "Bash" to "failed").mapIndexed { index, (name, state) ->
            """{"role":"tool","name":"$name","label":"step $index","state":"$state","atMs":${index + 2}}"""
        }
        chatBody = """{"turns":[{"role":"user","text":"Ask one","atMs":1,"cut":false},${tools.joinToString(",")}],"more":false}"""
        show()
        compose.waitUntil(20_000) { descriptionShown("6 tool calls, 1 failed, collapsed") }
        // Item L4: the closed run shows its one failed row under the line, and no other row.
        compose.onAllNodesWithContentDescription("Bash, step 5, failed").assertCountEquals(1)
        val others = listOf("Read", "Grep", "Edit", "Glob", "Write")
        for (name in others) compose.onNode(hasContentDescription("$name, ", substring = true)).assertDoesNotExist()
        val line = compose.onNodeWithContentDescription("6 tool calls, 1 failed, collapsed").getUnclippedBoundsInRoot()
        assertTrue(compose.onNodeWithContentDescription("Bash, step 5, failed").getUnclippedBoundsInRoot().top >= line.bottom)
        // Open: every row once, the failed row too.
        compose.onNodeWithContentDescription("6 tool calls, 1 failed, collapsed").performClick()
        for (name in others) compose.onNode(hasContentDescription("$name, ", substring = true)).assertExists()
        compose.onAllNodesWithContentDescription("Bash, step 5, failed").assertCountEquals(1)
        compose.onNodeWithContentDescription("6 tool calls, 1 failed, expanded").performClick()
        for (name in others) compose.onNode(hasContentDescription("$name, ", substring = true)).assertDoesNotExist()
        compose.onAllNodesWithContentDescription("Bash, step 5, failed").assertCountEquals(1)
    }

    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    @Test fun theRunArrowAndASingleRowArrowShareOneColumn() {
        chatTools = true
        val detail = "Long description ".repeat(20).trim()
        chatBody = """{"turns":[{"role":"tool","name":"Read","label":"$detail","state":"done","atMs":1},""" +
            """{"role":"assistant","text":"Answer one","atMs":2,"cut":false},""" +
            """{"role":"tool","name":"Bash","label":"run","state":"done","atMs":3},""" +
            """{"role":"tool","name":"Grep","label":"find","state":"done","atMs":4}],"more":false}"""
        show()
        compose.waitUntil(20_000) { descriptionShown("Tool description, collapsed") && descriptionShown("2 tool calls, collapsed") }
        // Item L4: both arrow centers sit 24 dp from the row end.
        val single = compose.onNodeWithContentDescription("Tool description, collapsed").getUnclippedBoundsInRoot()
        val run = compose.onNodeWithTag("tool-run-arrow", useUnmergedTree = true).getUnclippedBoundsInRoot()
        val line = compose.onNodeWithContentDescription("2 tool calls, collapsed").getUnclippedBoundsInRoot()
        val singleCenter = ((single.left + single.right) / 2).value
        val runCenter = ((run.left + run.right) / 2).value
        assertTrue("Expected equal centers, got $singleCenter and $runCenter", kotlin.math.abs(singleCenter - runCenter) <= 1f)
        assertTrue(kotlin.math.abs((line.right - 24.dp).value - runCenter) <= 1f)
    }

    @Test fun aNotConfirmedSendTurnsSentWhenTheChatShowsItWithNoNewRequest() {
        files = true
        chatBody = textChat
        messageResponse = { MockResponse().setResponseCode(500).setBody("{}") }
        val png = byteArrayOf(0x89.toByte(), 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4)
        show(
            shown = row.copy(canAttach = true),
            clock = { 1_000L },
            pickAttachments = { _, deliver ->
                deliver(listOf(PickedAttachment("k1", "photo.png", png.size.toLong(), readBytes = { png })))
            },
        )
        compose.waitUntil(20_000) { textShown("Answer one") && descriptionShown("Attach file") }
        compose.onNode(hasSetTextAction()).performTextInput("Phone hello")
        compose.onNodeWithContentDescription("Attach file").performClick()
        compose.onNodeWithText("Photo").performClick()
        compose.waitUntil(20_000) { textShown("photo.png, 12 B") }
        compose.onNodeWithText("Send").performClick()
        compose.waitUntil(20_000) { textShown(MESSAGE_FAILED) && textShown("Retry") }
        assertEquals(1, messages.size)
        fun phone(text: String, atMs: Int) = """{"role":"peer","name":"Phone",""" +
            """"text":"[Sent from the owner's phone (Pixel) through ASB.]\n$text","atMs":$atMs,"cut":false,"fromPhone":true}"""
        val base = """{"role":"user","text":"Ask one","atMs":1,"cut":false}"""
        // Item L5 (Addendum A): the same text from before the attempt start, another text, and an owner turn change nothing.
        chatBody = """{"turns":[$base,${phone("Phone hello", 500)},${phone("Other text", 2_000)},""" +
            """{"role":"user","text":"Phone hello","atMs":2000,"cut":false}],"more":false}"""
        compose.waitUntil(20_000) { textShown("Other text") }
        compose.waitForIdle()
        assertTrue(textShown(MESSAGE_FAILED))
        assertTrue(textShown("Retry"))
        assertTrue(textShown("photo.png, 12 B"))
        // The phone turn of this attempt shows: Sent, the field and the chip clear, and no request goes out.
        chatBody = """{"turns":[$base,${phone("Phone hello", 2_000)}],"more":false}"""
        compose.waitUntil(20_000) { textShown(MESSAGE_SENT) }
        assertFalse(textShown("Retry"))
        assertFalse(textShown("photo.png, 12 B"))
        assertEquals("", compose.onNode(hasSetTextAction()).fetchSemanticsNode()
            .config[SemanticsProperties.EditableText].text)
        compose.onNodeWithText("Send").assertIsNotEnabled()
        val held = chatCalls.get()
        compose.waitUntil(20_000) { chatCalls.get() > held }
        compose.waitForIdle()
        assertEquals(1, messages.size)
        assertEquals(1, uploads.size)
        assertTrue(textShown(MESSAGE_SENT))
    }

    @Test fun discardOpensAtTheRowStartAwayFromTheMicAndStopTakesTheSendPlace() {
        transcribe = true
        chatBody = textChat
        Shadows.shadowOf(ApplicationProvider.getApplicationContext<Application>())
            .grantPermissions(Manifest.permission.RECORD_AUDIO)
        show(audio = FakeVoiceAudio("ignored"))
        compose.waitUntil(20_000) { textShown("Answer one") && descriptionShown("Voice input") }
        val mic = compose.onNodeWithContentDescription("Voice input").getUnclippedBoundsInRoot()
        val send = compose.onNodeWithText("Send").getUnclippedBoundsInRoot()
        compose.onNodeWithContentDescription("Voice input").performClick()
        compose.waitUntil(20_000) { descriptionShown("Discard recording") }
        // Item L7: a second tap where Mic was cannot discard the recording.
        val discard = compose.onNodeWithContentDescription("Discard recording").getUnclippedBoundsInRoot()
        assertTrue("Discard $discard overlaps Mic $mic", discard.right <= mic.left || discard.left >= mic.right)
        assertTrue(discard.bottom - discard.top >= 48.dp)
        val recording = compose.onNode(hasContentDescription("Recording, ", substring = true)).getUnclippedBoundsInRoot()
        assertTrue(discard.right <= recording.left)
        val stop = compose.onNode(hasText("Stop") and hasClickAction()).getUnclippedBoundsInRoot()
        assertEquals(send.right, stop.right)
    }
}
