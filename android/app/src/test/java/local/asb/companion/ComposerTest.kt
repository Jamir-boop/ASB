package local.asb.companion

import java.net.InetAddress
import java.security.SecureRandom
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import local.asb.companion.data.AsbJson
import local.asb.companion.data.ChatTurn
import local.asb.companion.data.Endpoint
import local.asb.companion.data.Hello
import local.asb.companion.data.Palette
import local.asb.companion.data.Thread
import local.asb.companion.data.contrast
import local.asb.companion.data.parseChat
import local.asb.companion.net.AsbApi
import local.asb.companion.net.MemoryPaths
import local.asb.companion.net.MESSAGE_IN_FLIGHT
import local.asb.companion.net.MessageReply
import local.asb.companion.net.sha256Hex
import local.asb.companion.ui.ATTACH_MISSING_ERROR
import local.asb.companion.ui.Composer
import local.asb.companion.ui.ComposerStatus
import local.asb.companion.ui.DRAFT_LIMIT
import local.asb.companion.ui.DRAFT_LIMIT_ANNOUNCEMENT
import local.asb.companion.ui.DRAFT_OVER_LIMIT_NOTICE
import local.asb.companion.ui.MESSAGE_COUNT_SHOW
import local.asb.companion.ui.MESSAGE_FAILED
import local.asb.companion.ui.MESSAGE_LIMIT
import local.asb.companion.ui.MESSAGE_REFUSED_NOT_LIVE
import local.asb.companion.ui.MESSAGE_SENT
import local.asb.companion.ui.MESSAGE_SENT_AT_PROMPT
import local.asb.companion.ui.MESSAGE_SENT_WORKING
import local.asb.companion.ui.MESSAGE_SENDING
import local.asb.companion.ui.PHONE_TURN_LABEL
import local.asb.companion.ui.VOICE_RECORDING_STARTED
import local.asb.companion.ui.VOICE_STOP_HINT
import local.asb.companion.ui.activityColorsOf
import local.asb.companion.ui.attachLimitsLine
import local.asb.companion.ui.disabledSendButtonColors
import local.asb.companion.ui.draftOverLimit
import local.asb.companion.ui.draftCountText
import local.asb.companion.ui.hex
import local.asb.companion.ui.messageReasonLine
import local.asb.companion.ui.newMessageId
import local.asb.companion.ui.phoneTurnText
import local.asb.companion.ui.recordingSpeech
import local.asb.companion.ui.refreshAfterSend
import local.asb.companion.ui.takeCodePoints
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

// The P2 composer: the row fields, the hello switch, the state machine, the limits, the reply mapping, and the phone turn.
class ComposerTest {
    private lateinit var server: MockWebServer
    private lateinit var fingerprint: String
    private val messageId = "0123456789abcdef0123456789abcdef"

    @Before fun start() {
        val certificate = HeldCertificate.Builder().commonName("ASB composer test").ecdsa256().build()
        fingerprint = sha256Hex(certificate.certificate.encoded)
        server = MockWebServer().apply {
            useHttps(HandshakeCertificates.Builder().heldCertificate(certificate).build().sslSocketFactory(), false)
            start(InetAddress.getByName("127.0.0.1"), 0)
        }
    }

    @After fun stop() = server.shutdown()

    private fun api() = AsbApi(MemoryPaths(listOf(Endpoint("lan", "127.0.0.1"))), server.port, fingerprint, "t".repeat(43))

    private fun reply(code: Int, error: String) = MockResponse().setResponseCode(code).setBody("""{"error":"$error"}""")

    @Test fun theRowFieldsAndTheHelloSwitchParseAndAnOlderPcSendsNeither() {
        val row = AsbJson.decodeFromString<Thread>("""{"id":"cl/1","canMessage":false,"messageReason":"not-live"}""")
        assertEquals(false, row.canMessage)
        assertEquals("not-live", row.messageReason)
        assertEquals(true, AsbJson.decodeFromString<Thread>("""{"id":"cl/1","canMessage":true}""").canMessage)
        // An older engine sends neither field: the app shows no composer, and no reason line.
        val old = AsbJson.decodeFromString<Thread>("""{"id":"cl/1"}""")
        assertNull(old.canMessage)
        assertEquals("", old.messageReason)
        assertTrue(AsbJson.decodeFromString<Hello>("""{"api":1,"message":true}""").message)
        assertFalse(AsbJson.decodeFromString<Hello>("""{"api":1}""").message)
    }

    @Test fun theReasonLinesAreTheContractLines() {
        assertEquals("Open the session on the PC to send a message.", messageReasonLine("not-live"))
        assertEquals("The ASB message relay is not running on the PC.", messageReasonLine("relay"))
        // Unsupported shows no line and no composer; an unknown code shows nothing.
        assertNull(messageReasonLine("unsupported"))
        assertNull(messageReasonLine(""))
    }

    @Test fun theStateMachineKeepsTheDraftAndTheIdWhenAFailureIsRetried() {
        val ready = Composer(messageId = messageId)
        assertEquals(ComposerStatus.Ready, ready.status)
        assertFalse(ready.canSend())
        val typed = ready.type("Hello")
        assertEquals("Hello", typed.draft)
        assertEquals(messageId, typed.messageId)
        assertTrue(typed.canSend())
        // Sending locks the field and the button; it can send no second time.
        val sending = typed.sending()
        assertEquals(ComposerStatus.Sending, sending.status)
        assertFalse(sending.canSend())
        // A typed change while Sending changes nothing.
        assertEquals(sending, sending.type("Changed while sending"))
        // Failed keeps the draft and the ID, so Retry sends the same message once.
        val failed = sending.replied(MessageReply.Failed())
        assertEquals(ComposerStatus.Failed, failed.status)
        assertEquals("Hello", failed.draft)
        assertEquals(messageId, failed.messageId)
        assertEquals(MESSAGE_FAILED, failed.note(false))
        assertTrue(failed.canSend())
        // Retry sends the same ID.
        assertEquals(messageId, failed.sending().messageId)
        // A refusal shows the server text (or the rewritten not-live note) and keeps the draft.
        val refused = sending.replied(MessageReply.Refused("Open the session on the PC to send a message."))
        assertEquals(ComposerStatus.Refused, refused.status)
        assertEquals(MESSAGE_REFUSED_NOT_LIVE, refused.note(false))
        assertEquals("Hello", refused.draft)
        // An edit after a refusal is a new draft with a new ID, so the PC never answers it with the old stored reply.
        val edited = refused.type("Hello again")
        assertEquals(ComposerStatus.Ready, edited.status)
        assertNotEquals(messageId, edited.messageId)
        assertNull(edited.note(false))
    }

    @Test fun anInFlightOrUnconfirmedSendIsFailedAndRetryKeepsDraftAndId() = runBlocking {
        // A 503 can have reached the session: Failed, never Refused, and Retry sends the same messageId.
        server.enqueue(reply(503, "Not confirmed. Try again: the session gets it only once."))
        var state = Composer(draft = "Hello", messageId = messageId).sending()
        state = state.replied(api().sendMessage("one", state.messageId, state.draft, ""))
        assertEquals(ComposerStatus.Failed, state.status)
        assertEquals("Not confirmed. Try again: the session gets it only once.", state.note(false))
        assertEquals(messageId, state.sending().messageId)
        // The in-flight 409 is Failed too, with its text, and Retry keeps the same messageId.
        server.enqueue(reply(409, MESSAGE_IN_FLIGHT))
        val inFlight = Composer(draft = "Hello", messageId = messageId).sending()
            .replied(api().sendMessage("one", messageId, "Hello", ""))
        assertEquals(ComposerStatus.Failed, inFlight.status)
        assertEquals(MESSAGE_IN_FLIGHT, inFlight.note(false))
        assertEquals(messageId, inFlight.sending().messageId)
        // A failure with no server text shows the contract line.
        assertEquals(MESSAGE_FAILED, Composer(draft = "Hi", status = ComposerStatus.Sending)
            .replied(MessageReply.Failed()).note(false))
        // A 5xx with no `error` text shows the same contract line.
        server.enqueue(MockResponse().setResponseCode(500).setBody("{}"))
        assertEquals(MessageReply.Failed(), api().sendMessage("one", messageId, "Hi", ""))
        // A 409 with another text, and a 400, 404, 413, or 429, is Refused: a new edit makes a new messageId.
        for ((code, text) in listOf(409 to "Cannot send now. Try again on the PC.", 400 to "Invalid message.",
            404 to "Route is not available.", 413 to "The message is too long.",
            429 to "Too many messages. Try again in a minute.")) {
            server.enqueue(reply(code, text))
            val refused = Composer(draft = "Hello", messageId = messageId).sending()
                .replied(api().sendMessage("one", messageId, "Hello", ""))
            assertEquals(ComposerStatus.Refused, refused.status)
            assertEquals(text, refused.note(false))
            assertNotEquals(messageId, refused.type("Hello again").messageId)
        }
    }

    @Test fun sentClearsTheFieldAndNamesTheWorkingWait() {
        val sent = Composer(draft = "Hi", messageId = messageId, status = ComposerStatus.Sending).replied(MessageReply.Sent)
        assertEquals(ComposerStatus.Sent, sent.status)
        assertEquals("", sent.draft)
        assertNotEquals(messageId, sent.messageId)
        assertEquals(MESSAGE_SENT, sent.note(false))
        assertEquals(MESSAGE_SENT_WORKING, sent.note(true))
        // Item L1 (round 8): the status lines fit one 12 sp line of the phone (48 characters or fewer).
        assertEquals("Sent. The session reads it while it works.", MESSAGE_SENT_WORKING)
        assertEquals("Shorten to 4,000 characters to send.", DRAFT_OVER_LIMIT_NOTICE)
        for (line in listOf(MESSAGE_SENT_WORKING, DRAFT_OVER_LIMIT_NOTICE)) assertTrue(line, line.length <= 48)
        // A send-only row (an agy session) says the message waits for the session's prompt, also while it works.
        assertEquals("Sent. The session gets it when it is at its prompt.", MESSAGE_SENT_AT_PROMPT)
        assertEquals(MESSAGE_SENT_AT_PROMPT, sent.note(false, atPrompt = true))
        assertEquals(MESSAGE_SENT_AT_PROMPT, sent.note(true, atPrompt = true))
        // There is no Delivered state: Sent is the last one and the turn in the chat is the proof.
        assertEquals(ComposerStatus.entries.map { it.name },
            listOf("Ready", "Sending", "Sent", "Failed", "Refused"))
        // A null reply (a network error) is Failed, as the contract maps it.
        assertEquals(ComposerStatus.Failed, Composer(draft = "x").sending().replied(null).status)
        assertEquals(MESSAGE_SENDING, Composer(draft = "x").sending().note(false))
    }

    @Test fun theLimitIsFourThousandCodePointsAndCountsAstralCharacters() {
        // The send limit counts code points, not UTF-16 units.
        val astral = "😀".repeat(MESSAGE_LIMIT)
        assertEquals(MESSAGE_LIMIT, astral.codePointCount(0, astral.length))
        assertEquals(2 * MESSAGE_LIMIT, astral.length)
        assertEquals(astral, takeCodePoints(astral, MESSAGE_LIMIT))
        val composer = Composer().type(astral)
        assertEquals(astral, composer.draft)
        assertTrue(composer.canSend())
        val over = composer.type(astral + "😀")
        assertEquals(astral + "😀", over.draft)
        assertFalse(over.draftCut)
        assertFalse(over.canSend())
        assertTrue(over.type(astral).canSend())
    }

    @Test fun draftCutDistinguishesTruncationFromAnExactLimitAndClearsOnEdit() {
        val limit = "🟦".repeat(DRAFT_LIMIT)
        val exact = Composer().type(limit)
        assertFalse(exact.draftCut)
        val cut = exact.type(limit + "🟦")
        assertTrue(cut.draftCut)
        assertEquals(limit, cut.draft)
        assertEquals(exact.messageId, cut.messageId)
        assertFalse(cut.type("Shorter draft").draftCut)
        assertFalse(cut.replied(MessageReply.Sent).draftCut)
    }

    @Test fun aNewIdIs32LowercaseHexAndUnique() {
        val random = SecureRandom(byteArrayOf(1, 2, 3))
        val first = newMessageId(random)
        assertTrue(first.matches(Regex("[0-9a-f]{32}")))
        assertNotEquals(first, newMessageId())
        assertNotEquals(newMessageId(), newMessageId())
    }

    @Test fun theSendBodyHasTheIdAndTheTextAndMapsEachReply() = runBlocking {
        server.enqueue(MockResponse().setBody("""{"sent":true}"""))
        assertEquals(MessageReply.Sent, api().sendMessage("cl/1", messageId, "Hi \"there\"\nnow", ""))
        val request = server.takeRequest()
        assertEquals("POST", request.method)
        assertEquals("/phone/v1/threads/cl%2F1/message", request.path)
        assertEquals("""{"messageId":"$messageId","text":"Hi \"there\"\nnow"}""", request.body.readUtf8())
        // 400, 404, 409, 413, and 429 keep the server text, as it is.
        for ((code, text) in listOf(400 to "Invalid message.", 404 to "Route is not available.",
            409 to "Open the session on the PC to send a message.", 413 to "The message is too long.",
            429 to "Too many messages. Try again in a minute.")) {
            server.enqueue(reply(code, text))
            assertEquals(MessageReply.Refused(text), api().sendMessage("one", messageId, "Hi", ""))
        }
        // A 5xx is Failed, so Retry keeps the draft.
        // Every 5xx, 503 included, is Failed with the server text: the send may have reached the session.
        server.enqueue(reply(500, "Cannot send now."))
        assertEquals(MessageReply.Failed("Cannot send now."), api().sendMessage("one", messageId, "Hi", ""))
        server.enqueue(reply(503, "Not confirmed. Try again: the session gets it only once."))
        assertEquals(MessageReply.Failed("Not confirmed. Try again: the session gets it only once."),
            api().sendMessage("one", messageId, "Hi", ""))
        // A bad session ID never reaches the PC.
        assertEquals(MessageReply.Refused("Invalid session ID."), api().sendMessage("..", messageId, "Hi", ""))
    }

    @Test fun aMemberRowSendGoesToTheSameHomeRoute() = runBlocking {
        // A member row's message goes to the same route with its `m:` id; the home forwards it to the member once.
        server.enqueue(MockResponse().setBody("""{"sent":true}"""))
        val id = "m:aaaaaaaaaaaaaaaa:claude-desktop-code:1"
        assertEquals(MessageReply.Sent, api().sendMessage(id, messageId, "Hi", ""))
        val request = server.takeRequest()
        assertEquals("POST", request.method)
        assertEquals("/phone/v1/threads/$id/message", request.path)
    }

    @Test fun aTimeoutIsFailed() = runBlocking {
        // 192.0.2.1 is TEST-NET-1 and is never routed, so the connect timeout fires as a network error.
        val timeout = AsbApi(MemoryPaths(listOf(Endpoint("lan", "192.0.2.1"))), server.port, fingerprint, "t".repeat(43))
        assertEquals(MessageReply.Failed(), timeout.sendMessage("one", messageId, "Hi", ""))
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    @Test fun aSentMessageReadsTheChatAtOnceAndAgainAfterTwoSeconds() = runTest {
        var reads = 0
        launch { refreshAfterSend { reads++ } }
        runCurrent()
        assertEquals(1, reads)
        advanceTimeBy(1_999)
        runCurrent()
        assertEquals(1, reads)
        advanceTimeBy(2)
        runCurrent()
        assertEquals(2, reads)
    }

    @Test fun aPhoneTurnIsOnTheUserSideWithTheLabelAndWithoutItsFirstLine() {
        val turn = parseChat(AsbJson.parseToJsonElement(
            """{"turns":[{"role":"peer","name":"Phone","text":"[Sent from the owner's phone (Pixel) through ASB.]\nLook at the build",
                "atMs":1,"cut":false,"fromPhone":true}],"more":false}"""))!!.turns.single()
        assertTrue(turn.fromPhone)
        assertEquals("Look at the build", phoneTurnText(turn.text))
        assertEquals(PHONE_TURN_LABEL, "You, from the phone")
        // A peer turn without the field is a plain peer turn; a text with no line keeps nothing after the cut.
        assertEquals(false, ChatTurn("peer", "Phone", "x", 1, false).fromPhone)
        assertEquals("", phoneTurnText("No first line"))
        // A phone turn keeps the label only: the peer name is not shown for it.
        assertNotEquals(turn.name, PHONE_TURN_LABEL)
    }

    @Test fun theDraftCounterShowsFromThresholdAndCountsCodePoints() {
        assertEquals(3_600, MESSAGE_COUNT_SHOW)
        val below = "x".repeat(MESSAGE_COUNT_SHOW - 1)
        assertNull(draftCountText(below))
        assertFalse(draftOverLimit(below))
        val threshold = "x".repeat(MESSAGE_COUNT_SHOW)
        assertEquals("3,600 / 4,000", draftCountText(threshold))
        assertFalse(draftOverLimit(threshold))
        val limit = "x".repeat(MESSAGE_LIMIT)
        assertEquals("4,000 / 4,000 · Limit reached", draftCountText(limit))
        assertFalse(draftOverLimit(limit))
        assertTrue(draftOverLimit(limit + "x"))
        assertEquals("4,001 / 4,000", draftCountText(limit + "x"))
        assertEquals("4,000 character limit reached", DRAFT_LIMIT_ANNOUNCEMENT)
        val astral = "😀".repeat(MESSAGE_COUNT_SHOW)
        assertEquals("3,600 / 4,000", draftCountText(astral))
        assertFalse(draftOverLimit(astral))
    }

    @Test fun theAttachLimitsLineNamesTheCountAndSize() {
        assertEquals("Up to 4 files, 10 MiB each", attachLimitsLine())
    }

    @Test fun failureAndRefusalNotesUseContractTextAndErrorTone() {
        assertEquals("Delivery not confirmed. Retry will not send a duplicate.", MESSAGE_FAILED)
        assertEquals("Not sent. Open the session on the PC, then tap Send again.", MESSAGE_REFUSED_NOT_LIVE)
        val notLive = Composer(status = ComposerStatus.Refused, serverText = "Open the session on the PC to send a message.")
        assertTrue(notLive.isNotLiveRefusal())
        assertEquals(MESSAGE_REFUSED_NOT_LIVE, notLive.note(false))
        assertFalse(Composer(status = ComposerStatus.Failed, serverText = "Open the session on the PC to send a message.").isNotLiveRefusal())
        assertFalse(Composer(status = ComposerStatus.Ready, serverText = "Open the session on the PC to send a message.").isNotLiveRefusal())
        // Every other refusal keeps its own server/local text and is never rewritten to the not-live text.
        for (other in listOf(
            "Too many messages. Try again in a minute.",
            "The message is too long.",
            "Route is not available.",
            "Cannot send now: the ASB message relay is not running on the PC.",
            "This session cannot get messages from the phone.",
            ATTACH_MISSING_ERROR,
            "Too many files. Try again in a minute.",
            "Invalid message.",
            "Cannot send now. Try again on the PC.",
            "",
        )) {
            val composer = Composer(status = ComposerStatus.Refused, serverText = other)
            assertFalse(composer.isNotLiveRefusal())
            assertEquals(other, composer.note(false))
        }
        assertTrue(Composer(status = ComposerStatus.Failed).noteIsError())
        assertTrue(Composer(status = ComposerStatus.Refused).noteIsError())
        assertFalse(Composer(status = ComposerStatus.Ready).noteIsError())
        assertFalse(Composer(status = ComposerStatus.Sending).noteIsError())
        assertFalse(Composer(status = ComposerStatus.Sent).noteIsError())
    }

    @Test fun eachRefusalReasonFromTheServerKeepsItsOwnTextAndOnlyNotLiveRewrites() = runBlocking {
        val cases = listOf(
            Triple(409, "Open the session on the PC to send a message.", MESSAGE_REFUSED_NOT_LIVE),
            Triple(429, "Too many messages. Try again in a minute.", "Too many messages. Try again in a minute."),
            Triple(413, "The message is too long.", "The message is too long."),
            Triple(404, "Route is not available.", "Route is not available."),
            Triple(409, "Cannot send now: the ASB message relay is not running on the PC.",
                "Cannot send now: the ASB message relay is not running on the PC."),
            Triple(409, ATTACH_MISSING_ERROR, ATTACH_MISSING_ERROR),
            Triple(409, "This session cannot get messages from the phone.",
                "This session cannot get messages from the phone."),
            Triple(400, "Invalid message.", "Invalid message."),
            Triple(409, "Cannot send now. Try again on the PC.", "Cannot send now. Try again on the PC."),
        )
        for ((code, serverError, expectedNote) in cases) {
            server.enqueue(reply(code, serverError))
            val refused = Composer(draft = "Hello", messageId = messageId).sending()
                .replied(api().sendMessage("one", messageId, "Hello", ""))
            assertEquals(ComposerStatus.Refused, refused.status)
            assertTrue(refused.noteIsError())
            assertEquals("HTTP $code ($serverError)", expectedNote, refused.note(false))
        }
    }

    @Test fun retryAfterNotConfirmedPostsTheSameMessageId() = runBlocking {
        server.enqueue(MockResponse().setResponseCode(500).setBody("{}"))
        server.enqueue(MockResponse().setBody("""{"sent":true}"""))
        val client = api()
        val first = Composer(draft = "Check build", messageId = messageId).sending()
        val failed = first.replied(client.sendMessage("one", first.messageId, first.draft, ""))
        assertEquals(ComposerStatus.Failed, failed.status)
        assertEquals(MESSAGE_FAILED, failed.note(false))
        assertEquals(messageId, failed.messageId)

        val retry = failed.sending()
        val sent = retry.replied(client.sendMessage("one", retry.messageId, retry.draft, ""))
        assertEquals(ComposerStatus.Sent, sent.status)

        val req1 = server.takeRequest().body.readUtf8()
        val req2 = server.takeRequest().body.readUtf8()
        assertEquals("""{"messageId":"$messageId","text":"Check build"}""", req1)
        assertEquals(req1, req2)
    }

    @Test fun recordingSpeechUsesExactWholeSeconds() {
        assertEquals("Recording, 0 minutes 0 seconds", recordingSpeech(-500L))
        assertEquals("Recording, 0 minutes 0 seconds", recordingSpeech(0L))
        assertEquals("Recording, 0 minutes 4 seconds", recordingSpeech(4_500L))
        assertEquals("Recording, 0 minutes 7 seconds", recordingSpeech(7_000L))
        assertEquals("Recording, 0 minutes 9 seconds", recordingSpeech(9_999L))
        assertEquals("Recording, 0 minutes 10 seconds", recordingSpeech(10_000L))
        assertEquals("Recording, 1 minute 0 seconds", recordingSpeech(60_000L))
        assertEquals("Recording, 1 minute 1 second", recordingSpeech(61_000L))
        assertEquals("Recording, 2 minutes 15 seconds", recordingSpeech(135_000L))
        assertEquals("Recording started.", VOICE_RECORDING_STARTED)
        assertEquals("Stop or Back adds the text to your draft.", VOICE_STOP_HINT)
    }

    @Test fun disabledSendButtonColorsKeepAtLeastFourPointFiveContrastAcrossPalettes() {
        val palettes = listOf(
            Palette(),
            Palette(background = "#000000", text = "#ffffff", accent = "#ffb900"),
            Palette(mode = "custom", background = "#101418", text = "#e8e4dc", accent = "#f0b45a", muted = "#8e8b85"),
            Palette(background = "#fafafa", text = "#1c1c1e", accent = "#1a5fb4", muted = "#6e6e73"),
        )
        for (palette in palettes) {
            val disabled = disabledSendButtonColors(activityColorsOf(palette))
            val ratio = contrast(disabled.content.hex(), disabled.container.hex())
            assertTrue("Expected >= 4.5 contrast for $palette, got $ratio", ratio >= 4.5)
        }
    }

    @Test fun composerSourceWiresErrorSizeSendingProgressLimitAndVoiceAccessibility() {
        val source = java.io.File("src/main/java/local/asb/companion/ui/Composer.kt").readText()
        // Error note uses 13.sp with 20.sp lineHeight; non-error notes use 12.sp with an 18.sp lineHeight.
        assertTrue(source.contains("fontSize = 13.sp, lineHeight = 20.sp, color = colors.error"))
        // Indeterminate progress indicator shown directly under note while Sending.
        val noteIdx = source.indexOf("composer.note(working, atPrompt)")
        val sendingIdx = source.indexOf("if (composer.status == ComposerStatus.Sending)")
        val progressIdx = source.indexOf("LinearProgressIndicator(", sendingIdx)
        assertTrue(noteIdx in 0 until sendingIdx)
        assertTrue(progressIdx > sendingIdx)
        // Visible draft counter is not a live region; limit announcement mounts as its own polite live region.
        val countStart = source.indexOf("draftCountText(composer.draft)?.let")
        val countEnd = source.indexOf("if (overLimit)", countStart)
        assertTrue(countStart in 0 until countEnd)
        assertFalse(source.substring(countStart, countEnd).contains("liveRegion"))
        assertTrue(source.contains("contentDescription = DRAFT_LIMIT_ANNOUNCEMENT"))
        assertTrue(source.contains("contentDescription = VOICE_RECORDING_STARTED"))
        assertTrue(source.contains("Text(VOICE_STOP_HINT, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp, color = colors.muted)"))
        // Item L1: no composer line keeps the 11 sp size without a line height.
        val composer = source.substringAfter("internal fun MessageComposer(").substringBefore("private fun DraftAttachmentChips(")
        assertFalse(composer.contains("fontSize = 11.sp"))
        // Recording timer row keeps contentDescription without liveRegion.
        val timerSemanticsStart = source.indexOf("modifier = Modifier.semantics(mergeDescendants = true) {")
        assertTrue(timerSemanticsStart > 0)
        val timerSemanticsEnd = source.indexOf("}", timerSemanticsStart)
        val timerBlock = source.substring(timerSemanticsStart, timerSemanticsEnd)
        assertTrue(timerBlock.contains("contentDescription = recordingSpeech(voiceElapsedMs)"))
        assertFalse(timerBlock.contains("liveRegion"))
        // Not-live refusal renders inline Open on PC button.
        assertTrue(source.contains("showRefusalOpen && composer.isNotLiveRefusal()"))
        assertTrue(source.contains("if (openingOnPc) OPENING else OPEN_ON_PC"))
        assertTrue(source.contains("buttonColors(containerColor = colors.accent, contentColor = colors.background)"))
        assertTrue(source.contains("border = if (refusalOpen) BorderStroke(1.dp, colors.edge) else null"))
        // Disabled composer contrast wiring.
        assertTrue(source.contains("disabledLabelColor = colors.muted"))
        assertTrue(source.contains("disabledContentColor = colors.muted"))
        assertTrue(source.contains("disabledSendButtonColors(colors)"))
    }
}
