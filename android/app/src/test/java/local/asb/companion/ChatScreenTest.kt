package local.asb.companion

import java.net.InetAddress
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import local.asb.companion.data.AsbJson
import local.asb.companion.data.ChatReply
import local.asb.companion.data.ChatTurn
import local.asb.companion.data.Endpoint
import local.asb.companion.data.Palette
import local.asb.companion.data.Thread
import local.asb.companion.data.contrast
import local.asb.companion.data.parseChat
import local.asb.companion.net.AsbApi
import local.asb.companion.net.MemoryPaths
import local.asb.companion.net.NO_CHAT
import local.asb.companion.net.ROUTE_NOT_AVAILABLE
import local.asb.companion.net.sha256Hex
import local.asb.companion.ui.CHAT_EMPTY
import local.asb.companion.ui.CHAT_FAILED
import local.asb.companion.ui.CHAT_NONE
import local.asb.companion.ui.CHAT_OFF
import local.asb.companion.ui.CHAT_OLDER
import local.asb.companion.ui.CHAT_POLL_MS
import local.asb.companion.ui.Composer
import local.asb.companion.ui.ComposerStatus
import local.asb.companion.ui.chatShowsAttempt
import local.asb.companion.ui.hasNewChatReply
import local.asb.companion.ui.CHAT_REFRESH_CHECK
import local.asb.companion.ui.CHAT_REFRESH_FAILED
import local.asb.companion.ui.ChatEntry
import local.asb.companion.ui.ChatState
import local.asb.companion.ui.JUMP_TO_LATEST
import local.asb.companion.ui.JUMP_TO_LATEST_NEW_REPLY
import local.asb.companion.ui.activityColorsOf
import local.asb.companion.ui.chatBarSubtitle
import local.asb.companion.ui.chatBarSubtitleSpeech
import local.asb.companion.ui.chatEntries
import local.asb.companion.ui.chatFailureNotice
import local.asb.companion.ui.chatFooterLine
import local.asb.companion.ui.chatOffered
import local.asb.companion.ui.chatPolls
import local.asb.companion.ui.chatReadable
import local.asb.companion.ui.chatStateAfter
import local.asb.companion.ui.chatTurnLabel
import local.asb.companion.ui.chatTurnLabelIsPeer
import local.asb.companion.ui.entryShowsLeadingDivider
import local.asb.companion.ui.hex
import local.asb.companion.ui.isToolRunAfterAssistant
import local.asb.companion.ui.jumpToLatestLabel
import local.asb.companion.ui.jumpToLatestVisible
import local.asb.companion.ui.messageOffered
import local.asb.companion.ui.openOnPcOffered
import local.asb.companion.ui.canOpenLocalChatOnPc
import local.asb.companion.ui.toolRunStartPaddingDp
import local.asb.companion.ui.formatTime
import local.asb.companion.ui.undeliveredNotes
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

// The chat view (P1 contract): the strict parser, the reply mapping, the Chat button rule, and the poll state.
class ChatScreenTest {
    @Test fun olderHistoryCapsTextTurnsAndKeepsThePollingWindow() {
        fun reply(first: Int, last: Int, older: String? = "cursor") = local.asb.companion.data.ChatReply(
            (first..last).map { local.asb.companion.data.ChatTurn("user", "", "Turn $it", it.toLong(), false) },
            more = older != null, older = older)
        val newest = reply(301, 330)
        var history = local.asb.companion.ui.ChatHistory()
        for (last in 300 downTo 30 step 30) history = history.prepend(reply(last - 29, last), newest)
        assertEquals((31..330).toList(), history.shown(newest).turns.map { it.atMs.toInt() })
        assertNull(history.shown(newest).older)
        val refreshed = reply(302, 331)
        assertEquals((32..331).toList(), history.refresh(newest, refreshed).shown(refreshed).turns.map { it.atMs.toInt() })
    }

    @Test fun undeliveredNotesDecodeFromTheDashboardRowAndShowOldestFirst() {
        val old = AsbJson.decodeFromString<Thread>("""{"id":"agy:1","provider":"antigravity"}""")
        assertTrue(undeliveredNotes(old).isEmpty())
        val row = AsbJson.decodeFromString<Thread>("""{"id":"agy:1","provider":"antigravity","undelivered":[
            {"atMs":300000,"reason":"other","preview":"five"},
            {"atMs":240000,"reason":"receiver-closed","preview":"four"},
            {"atMs":180000,"reason":"paste-unverified","preview":"three"},
            {"atMs":120000,"reason":"expired-in-mailbox","preview":"two"},
            {"atMs":60000,"reason":"agy-not-at-stop","preview":"one"}]}""")
        assertEquals(listOf(
            "Not delivered at ${formatTime(60000)}: The session was not waiting for input.\n\"one\"",
            "Not delivered at ${formatTime(120000)}: The session did not stop within an hour.\n\"two\"",
            "Not delivered at ${formatTime(180000)}: The text could not be checked in the terminal.\n\"three\"",
            "Not delivered at ${formatTime(240000)}: The session closed before it read the message.\n\"four\"",
            "Not delivered at ${formatTime(300000)}: The session did not take the message.\n\"five\"",
        ), undeliveredNotes(row))
        assertTrue(undeliveredNotes(row.copy(remote = true)).isEmpty())
    }

    private lateinit var server: MockWebServer
    private lateinit var fingerprint: String

    @Before fun start() {
        val certificate = HeldCertificate.Builder().commonName("ASB chat test").ecdsa256().build()
        fingerprint = sha256Hex(certificate.certificate.encoded)
        server = MockWebServer().apply {
            useHttps(HandshakeCertificates.Builder().heldCertificate(certificate).build().sslSocketFactory(), false)
            start(InetAddress.getByName("127.0.0.1"), 0)
        }
    }

    @After fun stop() = server.shutdown()

    private fun api() = AsbApi(MemoryPaths(listOf(Endpoint("lan", "127.0.0.1"))), server.port, fingerprint, "t".repeat(43))

    private val sample = """{"api":1,"threadId":"cl/1","turns":[""" +
        """{"role":"user","text":"Ask one","atMs":1795832380317,"cut":false},""" +
        """{"role":"assistant","text":"Answer one…","atMs":1795832381317,"cut":true},""" +
        """{"role":"peer","name":"docs","text":"A message from docs","atMs":1795832382317,"cut":false}],"more":true}"""

    private fun reply(code: Int, error: String) = MockResponse().setResponseCode(code).setBody("""{"error":"$error"}""")

    @Test fun theParserKeepsAllThreeRolesCutAndMore() {
        val chat = parseChat(AsbJson.parseToJsonElement(sample))!!
        assertEquals(listOf("user", "assistant", "peer"), chat.turns.map { it.role })
        assertEquals(ChatTurn("user", "", "Ask one", 1795832380317, false), chat.turns[0])
        // A cut turn keeps the engine text as it is: it ends with … already.
        assertEquals(ChatTurn("assistant", "", "Answer one…", 1795832381317, true), chat.turns[1])
        assertEquals(ChatTurn("peer", "docs", "A message from docs", 1795832382317, false), chat.turns[2])
        assertTrue(chat.more)
        // More absent or a string is no reply.
        assertNull(parseChat(AsbJson.parseToJsonElement("""{"turns":[]}""")))
        assertNull(parseChat(AsbJson.parseToJsonElement("""{"turns":[],"more":"true"}""")))
    }

    @Test fun aPeerWithoutANameAndAnUnknownRoleDropOnlyThatTurn() {
        val body = """{"turns":[""" +
            """{"role":"peer","text":"No name","atMs":1,"cut":false},""" +
            """{"role":"system","text":"Unknown role","atMs":2,"cut":false},""" +
            """{"role":"user","atMs":3,"cut":false},""" +
            """{"role":"assistant","text":"Kept","atMs":4,"cut":false}],"more":false}"""
        val chat = parseChat(AsbJson.parseToJsonElement(body))!!
        assertEquals(listOf("Kept"), chat.turns.map { it.text })
        assertFalse(chat.more)
    }

    @Test fun chatAsksForTheRowAndDefaultLimit() = runBlocking {
        server.enqueue(MockResponse().setBody(sample))
        val result = api().chat("cl/1", "")
        assertEquals(AsbApi.ChatResult.Shown(parseChat(AsbJson.parseToJsonElement(sample))!!), result)
        val request = server.takeRequest()
        assertEquals("GET", request.method)
        assertEquals("/phone/v1/threads/cl%2F1/chat?limit=30", request.path)
        assertEquals("Bearer ${"t".repeat(43)}", request.getHeader("Authorization"))
    }

    @Test fun aMemberRowAsksTheSameHomeRoute() = runBlocking {
        // A member Desktop row goes to the same route with its `m:` id; the home forwards it to the member.
        server.enqueue(MockResponse().setBody(sample))
        assertEquals(AsbApi.ChatResult.Shown(parseChat(AsbJson.parseToJsonElement(sample))!!),
            api().chat("m:aaaaaaaaaaaaaaaa:claude-desktop-code:1", ""))
        // The colons of an `m:` id stay as they are; the id is one path segment.
        assertEquals("/phone/v1/threads/m:aaaaaaaaaaaaaaaa:claude-desktop-code:1/chat?limit=30",
            server.takeRequest().path)
    }

    @Test fun eachReplyMapsToItsChatState() = runBlocking {
        server.enqueue(MockResponse().setBody(sample))
        assertTrue(api().chat("one", "") is AsbApi.ChatResult.Shown)
        server.enqueue(reply(404, ROUTE_NOT_AVAILABLE))
        assertEquals(AsbApi.ChatResult.Off, api().chat("one", ""))
        server.enqueue(reply(404, NO_CHAT))
        assertEquals(AsbApi.ChatResult.NoChat, api().chat("one", ""))
        // Any other 404, a 500, and a bad body are Failed.
        server.enqueue(reply(404, "ASB session not found."))
        assertEquals(AsbApi.ChatResult.Failed, api().chat("one", ""))
        server.enqueue(reply(500, "Cannot read the chat."))
        assertEquals(AsbApi.ChatResult.Failed, api().chat("one", ""))
        server.enqueue(MockResponse().setBody("""{"turns":"x"}"""))
        assertEquals(AsbApi.ChatResult.Failed, api().chat("one", ""))
    }

    @Test fun aTimeoutIsFailed() = runBlocking {
        // 192.0.2.1 is TEST-NET-1 and is never routed, so the 3 s connect timeout fires: a SocketTimeoutException, as a network error.
        val timeout = AsbApi(MemoryPaths(listOf(Endpoint("lan", "192.0.2.1"))), server.port, fingerprint, "t".repeat(43))
        assertEquals(AsbApi.ChatResult.Failed, timeout.chat("one", ""))
    }

    @Test fun theChatButtonNeedsTheSwitchTheProviderAndALocalRow() {
        val row = Thread(id = "local_1", provider = "claude-desktop-code")
        assertTrue(chatOffered(row, true))
        // The switch off or absent (an older PC) offers no Chat.
        assertFalse(chatOffered(row, false))
        assertFalse(chatOffered(row, null))
        // Another provider offers no Chat without the PC's chat flag.
        assertFalse(chatOffered(row.copy(provider = "codex"), true))
    }

    @Test fun anOpenCodeRowOffersChatOnlyWhileThePcSetsItsFlag() {
        val row = Thread(id = "opencode:ses_1", provider = "opencode", chat = true)
        assertTrue(chatOffered(row, true))
        assertFalse(chatOffered(row, false))
        assertFalse(chatOffered(row, null))
        // An older PC (no flag) or a row without a reader offers no Chat.
        assertFalse(chatOffered(row.copy(chat = null), true))
        assertFalse(chatOffered(row.copy(chat = false), true))
        // A member OpenCode row whose home sets the flag offers Chat too.
        assertTrue(chatOffered(row.copy(id = "m:aaaaaaaaaaaaaaaa:opencode:ses_1"), true))
    }

    @Test fun aMemberDesktopRowOffersChatOnlyWhileTheHomeSetsItsFlag() {
        // A member Desktop row whose home sets chat: true offers Chat while the switch is on.
        val member = Thread(id = "m:aaaaaaaaaaaaaaaa:claude-desktop-code:1", provider = "claude-desktop-code", chat = true)
        assertTrue(chatOffered(member, true))
        assertFalse(chatOffered(member, false))
        assertFalse(chatOffered(member, null))
        // A member row without chat (an older home, or the member's chat off) has no Chat button.
        val older = member.copy(chat = null)
        assertFalse(chatOffered(older, true))
        assertFalse(chatOffered(member.copy(chat = false), true))
        // The home's flag decides for any provider: a home sets it only for a row with a chat reader.
        assertTrue(chatOffered(member.copy(provider = "opencode"), true))
        // A local row still needs no flag, and the field parses from a row body.
        assertTrue(chatOffered(Thread(id = "local_1", provider = "claude-desktop-code"), true))
        assertEquals(true, AsbJson.decodeFromString<Thread>(
            """{"id":"m:a:claude-desktop-code:1","provider":"claude-desktop-code","chat":true}""").chat)
        assertNull(AsbJson.decodeFromString<Thread>("""{"id":"local_1"}""").chat)
    }

    @Test fun aLiveAgyRowOffersMessageNotChat() {
        val agy = Thread(id = "agy:88888888-8888-4888-8888-888888888888", provider = "antigravity", canMessage = true)
        // The agy row has no chat reader: Message shows, Chat does not, and the same screen is send-only.
        assertTrue(messageOffered(agy, true))
        assertFalse(chatOffered(agy, true))
        assertFalse(chatReadable(agy))
        assertFalse(messageOffered(agy, false))
        assertFalse(messageOffered(agy, null))
        // A row that cannot message now, a row that has Chat, and any other provider offer no Message.
        assertFalse(messageOffered(agy.copy(canMessage = false), true))
        assertFalse(messageOffered(agy.copy(chat = true), true))
        assertFalse(messageOffered(agy.copy(provider = "codex", chat = false), true))
        // A member agy row with its own live Bridge offers Message too.
        assertTrue(messageOffered(agy.copy(id = "m:aaaaaaaaaaaaaaaa:agy:1"), true))
        // Every other row keeps the chat, and a null row (left the board) does too.
        assertTrue(chatReadable(Thread(id = "local_1", provider = "claude-desktop-code")))
        assertTrue(chatReadable(Thread(id = "opencode:1", provider = "opencode", chat = true)))
        assertTrue(chatReadable(null))
    }

    @Test fun theOpenButtonShowsOnlyForANotLiveLocalRowThePcCanOpen() {
        val local = Thread(id = "local_1", provider = "claude-desktop-code", canMessage = false,
            messageReason = "not-live", canOpen = true)
        assertTrue(openOnPcOffered(local))
        // No other reason: relay, unsupported, none (an older PC), and none with an empty messageReason.
        for (reason in listOf("relay", "unsupported", "")) {
            assertFalse(openOnPcOffered(local.copy(messageReason = reason)))
        }
        // A member row never offers it, and the PC must be able to open the row.
        assertFalse(openOnPcOffered(local.copy(id = "m:aaaaaaaaaaaaaaaa:claude-desktop-code:1")))
        assertFalse(openOnPcOffered(local.copy(canOpen = false)))
        // A live row (canMessage true) and an older PC's row with no canMessage field offer none.
        assertFalse(openOnPcOffered(local.copy(canMessage = true)))
        assertFalse(openOnPcOffered(local.copy(canMessage = null)))
        assertFalse(openOnPcOffered(null))
    }

    @Test fun offDropsTheTurnsAndFailedKeepsThem() {
        val shown = ChatState(reply = parseChat(AsbJson.parseToJsonElement(sample)))
        assertEquals(ChatState(off = true), chatStateAfter(shown, AsbApi.ChatResult.Off))
        assertEquals(ChatState(none = true), chatStateAfter(shown, AsbApi.ChatResult.NoChat))
        assertEquals(shown.copy(failed = true), chatStateAfter(shown, AsbApi.ChatResult.Failed))
        // A failure before any turn shows the failure alone.
        assertEquals(ChatState(failed = true), chatStateAfter(ChatState(), AsbApi.ChatResult.Failed))
    }

    @Test fun notModifiedKeepsTheShownStateAndATagSurvivesAFailure() {
        val shown = ChatState(reply = parseChat(AsbJson.parseToJsonElement(sample)), etag = "\"w\"")
        // A 304 keeps the list exactly: the same reply, the same tag, and no failed note.
        assertEquals(shown, chatStateAfter(shown, AsbApi.ChatResult.NotModified))
        // A 200 with a tag replaces it; a 200 with no tag (an older PC, or a non-200 code) drops it, so the next read is full.
        assertEquals(ChatState(reply = shown.reply, etag = "\"next\""),
            chatStateAfter(shown, AsbApi.ChatResult.Shown(shown.reply!!, "\"next\"")))
        assertEquals(ChatState(reply = shown.reply), chatStateAfter(shown, AsbApi.ChatResult.Shown(shown.reply)))
        // A failure keeps the turns and drops the tag, so the retry is a full read.
        assertEquals(ChatState(reply = shown.reply, failed = true),
            chatStateAfter(shown, AsbApi.ChatResult.Failed))
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    @Test fun thePollReadsNowAndUntilTheScreenLeaves() = runTest {
        var loads = 0
        val answer = ChatReply(listOf(ChatTurn("user", "", "T", 1, false)), false)
        val job = launch { chatPolls { _ -> loads++; AsbApi.ChatResult.Shown(answer) }.collect {} }
        runCurrent()
        assertEquals(1, loads)
        advanceTimeBy(CHAT_POLL_MS + 1)
        runCurrent()
        assertEquals(2, loads)
        job.cancel()
        advanceTimeBy(CHAT_POLL_MS * 3)
        runCurrent()
        assertEquals(2, loads)
    }

    @Test fun theStateWordsAreTheContractWords() {
        assertEquals("Turn on Send message text to phones on the PC to see the chat.", CHAT_OFF)
        assertEquals("This session has no chat to show.", CHAT_NONE)
        assertEquals("Cannot load the chat. Retrying.", CHAT_FAILED)
        assertEquals("Showing the last loaded messages. Retrying.", CHAT_REFRESH_FAILED)
        assertEquals("Check that ASB runs on the PC and that the phone can reach it.", CHAT_REFRESH_CHECK)
        assertEquals("No messages yet.", CHAT_EMPTY)
        assertEquals("Older turns are not shown.", CHAT_OLDER)
    }

    @Test fun assistantTurnLabelFollowsTheSessionProvider() {
        val assistant = ChatTurn("assistant", "", "Hi", 1, false)
        assertEquals("Codex", chatTurnLabel(assistant, "codex"))
        assertEquals("OpenCode", chatTurnLabel(assistant, "opencode"))
        assertEquals("Antigravity", chatTurnLabel(assistant, "antigravity"))
        assertEquals("Claude", chatTurnLabel(assistant, "claude-desktop-code"))
        assertEquals("Claude", chatTurnLabel(assistant, "claude-code"))
        assertEquals("Claude", chatTurnLabel(assistant, "claude"))
        assertEquals("Assistant", chatTurnLabel(assistant, "other"))
        assertEquals("Assistant", chatTurnLabel(assistant, ""))
        assertEquals("Assistant", chatTurnLabel(assistant))
        assertEquals("You", chatTurnLabel(ChatTurn("user", "", "Hi", 1, false), "codex"))
        assertEquals("You, from the phone",
            chatTurnLabel(ChatTurn("peer", "Phone", "Hi", 1, false, fromPhone = true), "codex"))
        assertEquals("Peer · docs", chatTurnLabel(ChatTurn("peer", "docs", "Hi", 1, false), "codex"))
    }

    @Test fun theTopBarSubtitleIncludesLocalMachineCliAndModel() {
        val local = Thread(title = "Fix", model = "claude-opus-5-5[1m]", effort = "max")
        assertEquals("studio-pc · Opus 5.5 · 1M · max", chatBarSubtitle(local, "studio-pc"))
        assertEquals("studio-pc, Model Opus 5.5 1M, effort max", chatBarSubtitleSpeech(local, "studio-pc"))
        assertEquals("Opus 5.5 · 1M · max", chatBarSubtitle(local, "   "))
        assertEquals("Model Opus 5.5 1M, effort max", chatBarSubtitleSpeech(local, "   "))
        val cli = local.copy(surface = "cli")
        assertEquals("studio-pc · CLI · Opus 5.5 · 1M · max", chatBarSubtitle(cli, "studio-pc"))
        assertEquals("studio-pc, CLI, Model Opus 5.5 1M, effort max", chatBarSubtitleSpeech(cli, "studio-pc"))
        assertEquals("CLI · Opus 5.5 · 1M · max", chatBarSubtitle(local.copy(inTerminal = true), ""))
        assertEquals("CLI, Model Opus 5.5 1M, effort max", chatBarSubtitleSpeech(local.copy(inTerminal = true), ""))
        // A member row names its own machine and ignores the local machine name.
        val member = Thread(title = "Fix", remote = true, machineName = "workLP",
            model = "claude-sonnet-4-5", effort = "high")
        assertEquals("workLP · Sonnet 4.5 · high", chatBarSubtitle(member, "studio-pc"))
        assertEquals("workLP, Model Sonnet 4.5, effort high", chatBarSubtitleSpeech(member, "studio-pc"))
        assertEquals("another machine", chatBarSubtitle(Thread(title = "Fix", remote = true), "studio-pc"))
        assertEquals("another machine", chatBarSubtitleSpeech(Thread(title = "Fix", remote = true), "studio-pc"))
    }

    @Test fun failureNoticeDistinguishesFirstLoadAndRefresh() {
        val reply = parseChat(AsbJson.parseToJsonElement(sample))!!
        // First-load failure keeps the first-load text even across retries.
        val first1 = chatStateAfter(ChatState(), AsbApi.ChatResult.Failed)
        val first2 = chatStateAfter(first1, AsbApi.ChatResult.Failed)
        assertEquals(CHAT_FAILED, chatFailureNotice(first1))
        assertEquals(CHAT_FAILED, chatFailureNotice(first2))
        // Refresh failure keeps the last loaded turns and includes the check hint from the first failure.
        val shown = ChatState(reply = reply, etag = "\"w\"")
        assertNull(chatFailureNotice(shown))
        val refresh1 = chatStateAfter(shown, AsbApi.ChatResult.Failed)
        val refresh2 = chatStateAfter(refresh1, AsbApi.ChatResult.Failed)
        assertEquals("$CHAT_REFRESH_FAILED $CHAT_REFRESH_CHECK", chatFailureNotice(refresh1))
        assertEquals("$CHAT_REFRESH_FAILED $CHAT_REFRESH_CHECK", chatFailureNotice(refresh2))
        // A good read clears the failed flag and the notice.
        val recovered = chatStateAfter(refresh2, AsbApi.ChatResult.Shown(reply, "\"next\""))
        assertFalse(recovered.failed)
        assertNull(chatFailureNotice(recovered))
    }

    @Test fun errorNoticeColorMeetsContrastFloor() {
        val defaultPalette = Palette()
        assertTrue(contrast(activityColorsOf(defaultPalette).error.hex(), defaultPalette.background) >= 4.5)
        val customDark = Palette(
            background = "#261c24", text = "#f4edf2", accent = "#d99b26", muted = "#b5a6b1", divider = "#3d303a",
        )
        assertTrue(contrast(activityColorsOf(customDark).error.hex(), customDark.background) >= 4.5)
    }

    @Test fun onlyNewOrChangedAssistantAndPeerTurnsCountAsReplies() {
        val assistant = ChatTurn("assistant", "", "start", 1, false)
        val owner = ChatTurn("user", "", "thanks", 2, false, fromPhone = true)
        val peer = ChatTurn("peer", "Writer", "reply", 3, false)
        val tool = ChatTurn("tool", "Read", "file", 4, false, state = "done")
        assertFalse(hasNewChatReply(listOf(assistant), listOf(assistant, owner, tool)))
        assertFalse(hasNewChatReply(listOf(peer, assistant), listOf(assistant, owner)))
        assertTrue(hasNewChatReply(listOf(assistant, owner), listOf(assistant.copy(text = "finished"), owner)))
        assertTrue(hasNewChatReply(listOf(assistant), listOf(assistant, peer)))
        assertTrue(hasNewChatReply(listOf(assistant), listOf(assistant, assistant)))
    }

    @Test fun footerLineShowsReadOnlyWhenNotLiveRowCannotOpen() {
        val openable = Thread(id = "local_1", canMessage = false, messageReason = "not-live", canOpen = true)
        assertEquals("Open the session on the PC to send a message.", chatFooterLine(openable))
        // CLI (cannot open) and member rows show Read-only on the phone.
        assertEquals("Read-only on the phone. Open this session on the PC to reply.",
            chatFooterLine(openable.copy(canOpen = false, surface = "cli")))
        val member = openable.copy(id = "m:aaaaaaaaaaaaaaaa:claude-desktop-code:1", remote = true, machineName = "home")
        assertEquals("Read-only on the phone. Open this session on home to reply.", chatFooterLine(member, "local"))
        assertEquals("Read-only on the phone. Open this session on local to reply.",
            chatFooterLine(openable.copy(canOpen = false), "local"))
        assertEquals("The ASB message relay is not running on the PC.", chatFooterLine(openable.copy(messageReason = "relay")))
        assertNull(chatFooterLine(openable.copy(messageReason = "unsupported")))
        assertNull(chatFooterLine(openable.copy(canMessage = true)))
        assertNull(chatFooterLine(openable.copy(canMessage = null)))
    }

    @Test fun toolRunAfterAssistantSkipsDividerAndIndents() {
        val entries = chatEntries(listOf(
            ChatTurn("user", "", "Check tests", 1, false),
            ChatTurn("tool", "Bash", "npm test", 2, false, state = "done"),
            ChatTurn("assistant", "", "Checking", 3, false),
            ChatTurn("tool", "Read", "App.kt", 4, false, state = "done"),
            ChatTurn("user", "", "Thanks", 5, false),
            ChatTurn("tool", "Edit", "App.kt", 6, false, state = "done"),
            ChatTurn("assistant", "", "Done", 7, false),
        ))
        // Entry 0: first user turn has no leading divider.
        assertFalse(isToolRunAfterAssistant(entries, 0))
        assertFalse(entryShowsLeadingDivider(entries, 0))
        // Entry 1: tool run after user turn keeps divider and 12 dp start padding.
        assertTrue(entries[1] is ChatEntry.Tools)
        assertFalse(isToolRunAfterAssistant(entries, 1))
        assertTrue(entryShowsLeadingDivider(entries, 1))
        assertEquals(12, toolRunStartPaddingDp(entries, 1))
        // Entry 2: assistant turn after tool run keeps divider.
        assertTrue(entryShowsLeadingDivider(entries, 2))
        // Entry 3: tool run directly after assistant turn skips divider and uses 20 dp start padding.
        assertTrue(entries[3] is ChatEntry.Tools)
        assertTrue(isToolRunAfterAssistant(entries, 3))
        assertFalse(entryShowsLeadingDivider(entries, 3))
        assertEquals(20, toolRunStartPaddingDp(entries, 3))
        // Entry 4: user turn after tool run keeps divider.
        assertTrue(entryShowsLeadingDivider(entries, 4))
        // Entry 5: tool run after user turn keeps divider and 12 dp start padding.
        assertFalse(isToolRunAfterAssistant(entries, 5))
        assertTrue(entryShowsLeadingDivider(entries, 5))
        assertEquals(12, toolRunStartPaddingDp(entries, 5))
        // Entry 6: assistant turn after tool run keeps divider.
        assertTrue(entryShowsLeadingDivider(entries, 6))
    }

    @Test fun chatTurnLabelIsPeerOnlyForNonPhonePeers() {
        assertTrue(chatTurnLabelIsPeer(ChatTurn("peer", "docs", "Hi", 1, false)))
        assertTrue(chatTurnLabelIsPeer(ChatTurn("peer", "", "Hi", 1, false)))
        assertFalse(chatTurnLabelIsPeer(ChatTurn("peer", "Phone", "Hi", 1, false, fromPhone = true)))
        assertFalse(chatTurnLabelIsPeer(ChatTurn("user", "", "Hi", 1, false)))
        assertFalse(chatTurnLabelIsPeer(ChatTurn("assistant", "", "Hi", 1, false)))
    }

    @Test fun canOpenLocalChatOnPcOnlyForOpenableLocalRows() {
        val local = Thread(id = "local_1", canOpen = true)
        assertTrue(canOpenLocalChatOnPc(local))
        assertFalse(canOpenLocalChatOnPc(local.copy(canOpen = false)))
        assertFalse(canOpenLocalChatOnPc(local.copy(remote = true)))
        assertFalse(canOpenLocalChatOnPc(local.copy(id = "m:aaaaaaaaaaaaaaaa:claude-desktop-code:1")))
        assertFalse(canOpenLocalChatOnPc(null))
    }

    @Test fun jumpToLatestVisibilityAndLabel() {
        assertTrue(jumpToLatestVisible(hasTurns = true, canScrollForward = true, mentionShown = false))
        assertFalse(jumpToLatestVisible(hasTurns = false, canScrollForward = true, mentionShown = false))
        assertFalse(jumpToLatestVisible(hasTurns = true, canScrollForward = false, mentionShown = false))
        assertFalse(jumpToLatestVisible(hasTurns = true, canScrollForward = true, mentionShown = true))

        assertEquals(JUMP_TO_LATEST, jumpToLatestLabel(false))
        assertEquals("Jump to latest", jumpToLatestLabel(false))
        assertEquals(JUMP_TO_LATEST_NEW_REPLY, jumpToLatestLabel(true))
        assertEquals("New reply · Jump to latest", jumpToLatestLabel(true))
    }

    @Test fun aNotConfirmedAttemptResolvesOnlyOnItsOwnPhoneTurnAfterItsStart() {
        // Item L5 (Addendum A): the chat shows the phone turn, so the attempt is Sent with no request.
        val failed = Composer(draft = " Phone hello ", status = ComposerStatus.Failed)
        fun phone(text: String, atMs: Long) = ChatTurn("peer", "Phone",
            "[Sent from the owner's phone (Pixel) through ASB.]\n$text", atMs, false, fromPhone = true)
        assertTrue(chatShowsAttempt(failed, 1_000, listOf(phone("Phone hello", 1_000))))
        assertTrue(chatShowsAttempt(failed, 1_000, listOf(phone("Other", 2_000), phone("Phone hello\n", 2_000))))
        // A matching text from before the attempt start, another text, and a turn that is not from the phone do not.
        assertFalse(chatShowsAttempt(failed, 1_000, listOf(phone("Phone hello", 999))))
        assertFalse(chatShowsAttempt(failed, 1_000, listOf(phone("Phone hello again", 2_000))))
        assertFalse(chatShowsAttempt(failed, 1_000, listOf(ChatTurn("user", "", "Phone hello", 2_000, false))))
        assertFalse(chatShowsAttempt(failed, 1_000, emptyList()))
        // Only the not-confirmed state resolves: never Refused, and not Ready, Sending, or Sent.
        for (status in listOf(ComposerStatus.Refused, ComposerStatus.Ready, ComposerStatus.Sending, ComposerStatus.Sent)) {
            assertFalse(status.name, chatShowsAttempt(failed.copy(status = status), 1_000, listOf(phone("Phone hello", 2_000))))
        }
    }

    @Test fun chatScreenSourceHasNoBubbles() {
        val source = java.io.File("src/main/java/local/asb/companion/ui/ChatScreen.kt").readText()
        assertTrue(source.contains("FontWeight.SemiBold"))
        assertTrue(source.contains("12.sp"))
        assertTrue(source.contains("18.sp"))
        assertFalse(source.contains("RoundedCornerShape"))
    }

    @Test fun openOnPcUsesTheMonitorGlyphAndKeepsItsLabel() {
        // Item L8: a monitor outline (screen 3,4 to 21,16, stand, base) replaces the exit arrow; the button keeps its label.
        val source = java.io.File("src/main/java/local/asb/companion/ui/ChatScreen.kt").readText()
        assertFalse(source.contains("ExitToApp"))
        assertTrue(source.contains("Icon(OpenOnPcIcon, contentDescription = OPEN_ON_PC,"))
        val icon = source.substringAfter("private val OpenOnPcIcon = ").substringBefore("}.build()")
        assertTrue(icon.contains("ImageVector.Builder(\"OpenOnPc\", 24.dp, 24.dp, 24f, 24f)"))
        assertTrue(icon.contains("strokeLineWidth = 1.8f, strokeLineCap = StrokeCap.Round"))
        for (step in listOf("moveTo(3f, 4f)", "horizontalLineTo(21f)", "verticalLineTo(16f)", "moveTo(12f, 16f)",
            "verticalLineTo(20f)", "moveTo(8f, 20f)", "horizontalLineTo(16f)")) assertTrue(step, icon.contains(step))
    }
}
