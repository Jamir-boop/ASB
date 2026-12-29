package local.asb.companion

import java.security.SecureRandom
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import local.asb.companion.data.AsbJson
import local.asb.companion.data.ChatTurn
import local.asb.companion.data.Palette
import local.asb.companion.data.Thread
import local.asb.companion.data.contrast
import local.asb.companion.data.parseChat
import local.asb.companion.net.MESSAGE_IN_FLIGHT
import local.asb.companion.net.MessageReply
import local.asb.companion.ui.ATTACH_MISSING_ERROR
import local.asb.companion.ui.Composer
import local.asb.companion.ui.ComposerStatus
import local.asb.companion.ui.DRAFT_LIMIT
import local.asb.companion.ui.MESSAGE_FAILED
import local.asb.companion.ui.MESSAGE_FAILED_OLD
import local.asb.companion.ui.MESSAGE_ID_KNOWN_MS
import local.asb.companion.ui.MESSAGE_REFUSED_NOT_LIVE
import local.asb.companion.ui.MESSAGE_SENT
import local.asb.companion.ui.MESSAGE_SENT_AT_PROMPT
import local.asb.companion.ui.MESSAGE_SENT_WORKING
import local.asb.companion.ui.MESSAGE_SENDING
import local.asb.companion.ui.activityColorsOf
import local.asb.companion.ui.attachLimitsLine
import local.asb.companion.ui.composerHint
import local.asb.companion.ui.disabledSendButtonColors
import local.asb.companion.ui.draftCountText
import local.asb.companion.ui.draftLimitAnnouncement
import local.asb.companion.ui.draftOverLimitNotice
import local.asb.companion.ui.hex
import local.asb.companion.ui.messageReasonLine
import local.asb.companion.ui.newMessageId
import local.asb.companion.ui.phoneMessageLimit
import local.asb.companion.ui.chatTurnLabel
import local.asb.companion.ui.phoneTurnText
import local.asb.companion.ui.sentTurnText
import local.asb.companion.ui.refreshAfterSend
import local.asb.companion.ui.takeCodePoints
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

// The P2 composer: the row fields, the state machine, the limits, the reply mapping, and the phone turn.
class ComposerTest {
    private lateinit var tls: TlsTestServer
    private val server: MockWebServer get() = tls.server
    private val messageId = "0123456789abcdef0123456789abcdef"

    @Before fun start() { tls = TlsTestServer.start("ASB composer test") }

    @After fun stop() = tls.shutdown()

    private fun api() = tls.api()

    private fun reply(code: Int, error: String) = MockResponse().setResponseCode(code).setBody("""{"error":"$error"}""")

    @Test fun theRowFieldsParseAndAnOlderPcSendsNeither() {
        val row = AsbJson.decodeFromString<Thread>("""{"id":"cl/1","canMessage":false,"messageReason":"not-live"}""")
        assertEquals(false, row.canMessage)
        assertEquals("not-live", row.messageReason)
        assertEquals(true, AsbJson.decodeFromString<Thread>("""{"id":"cl/1","canMessage":true}""").canMessage)
        // An older engine sends neither field: the app shows no composer, and no reason line.
        val old = AsbJson.decodeFromString<Thread>("""{"id":"cl/1"}""")
        assertNull(old.canMessage)
        assertEquals("", old.messageReason)
    }

    @Test fun theReasonLinesAreTheContractLines() {
        assertEquals("Open the session on the PC to send a message.", messageReasonLine("not-live"))
        assertEquals("The ASB message relay is not running on the PC.", messageReasonLine("relay"))
        // Unsupported shows no line and no composer; an unknown code shows nothing.
        assertNull(messageReasonLine("unsupported"))
        assertNull(messageReasonLine(""))
    }

    @Test fun theEmptyFieldInvitesAMessageAndKeepsTheLabelSuffix() {
        assertEquals("Write a message", composerHint("Message"))
        assertEquals("Write a message (not the answer)", composerHint("Message (not the answer)"))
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
        assertTrue(MESSAGE_SENT_WORKING.length <= 48)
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

    @Test fun onlyAntigravityUsesTheLowerSendLimit() {
        assertEquals(4_000, phoneMessageLimit("antigravity"))
        for (provider in listOf("claude", "claude-code", "claude-desktop-code", "codex", "opencode", "pi", "mcode", null)) {
            assertEquals(12_000, phoneMessageLimit(provider))
        }
    }

    @Test fun sendLimitsCountCodePointsNotUtf16Units() {
        // The send limit counts code points, not UTF-16 units.
        for (limit in listOf(12_000, 4_000)) {
            val astral = "😀".repeat(limit)
            assertEquals(astral, takeCodePoints(astral, limit))
            val composer = Composer().type(astral)
            assertEquals(astral, composer.draft)
            assertTrue(composer.canSend(limit))
            val over = composer.type(astral + "😀")
            assertEquals(astral + "😀", over.draft)
            assertFalse(over.draftCut)
            assertFalse(over.canSend(limit))
            assertTrue(over.type(astral).canSend(limit))
        }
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
        val timeout = tls.api(host = "192.0.2.1")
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
        assertEquals("You", chatTurnLabel(turn))
        // A peer turn without the field is a plain peer turn; a text without the owner line keeps all its lines.
        assertEquals(false, ChatTurn("peer", "Phone", "x", 1, false).fromPhone)
        assertEquals("One line", phoneTurnText("One line"))
        assertEquals("First\nSecond", phoneTurnText("First\nSecond"))
        assertEquals("One line", sentTurnText(turn.copy(text = "One line")))
        // A phone turn shows as the owner's own turn: the peer name is not shown for it.
        assertNotEquals(turn.name, chatTurnLabel(turn))
    }

    @Test fun draftCounterAndNoticesUseTheSendLimit() {
        assertNull(draftCountText(10_799, 12_000))
        assertEquals("10,800 / 12,000", draftCountText(10_800, 12_000))
        assertEquals("12,000 / 12,000 · Limit reached", draftCountText(12_000, 12_000))
        assertEquals("12,001 / 12,000", draftCountText(12_001, 12_000))
        assertEquals("12,000 character limit reached", draftLimitAnnouncement(12_000))
        val notice = draftOverLimitNotice(12_000)
        assertEquals("Shorten to 12,000 characters to send.", notice)
        assertTrue(notice.length <= 48)

        assertNull(draftCountText(3_599, 4_000))
        assertEquals("3,600 / 4,000", draftCountText(3_600, 4_000))
        assertEquals("4,000 / 4,000 · Limit reached", draftCountText(4_000, 4_000))
        assertEquals("4,000 character limit reached", draftLimitAnnouncement(4_000))
        assertEquals("Shorten to 4,000 characters to send.", draftOverLimitNotice(4_000))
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

    @Test fun anOldNotConfirmedAttemptNoLongerPromisesThatRetrySendsNoDuplicate() {
        val failed = Composer(draft = "Hello", messageId = messageId).sending(1_000).replied(MessageReply.Failed("Not confirmed."))
        assertEquals(failed, failed.noteOldAttempt(1_000 + MESSAGE_ID_KNOWN_MS - 1))
        // The first attempt counts, and a refusal of the Retry does not say that the first one did not arrive.
        val refused = failed.sending(300_000).replied(MessageReply.Refused("Too many messages. Try again in a minute."))
        for (attempt in listOf(failed, refused)) {
            val old = attempt.noteOldAttempt(1_000 + MESSAGE_ID_KNOWN_MS)
            assertEquals(ComposerStatus.Failed, old.status)
            assertEquals(MESSAGE_FAILED_OLD, old.note(false))
            assertEquals(messageId, old.messageId)
            // The first attempt can have arrived, so a new attempt brings no new promise. A new draft starts again.
            assertEquals(MESSAGE_FAILED_OLD, old.sending(900_000).replied(null).note(false))
            assertEquals(MESSAGE_FAILED, old.type("Hello again").sending(900_000).replied(null).note(false))
        }
        // A message that was only refused never arrived.
        val onlyRefused = Composer(draft = "Hello").sending(1_000).replied(MessageReply.Refused("Invalid message."))
        assertEquals(onlyRefused, onlyRefused.noteOldAttempt(Long.MAX_VALUE))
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
}
