package local.asb.companion

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.font.FontFamily
import local.asb.companion.data.Palette
import kotlinx.coroutines.runBlocking
import local.asb.companion.data.AsbJson
import local.asb.companion.data.ChatAttachment
import local.asb.companion.data.ChatTurn
import local.asb.companion.data.Hello
import local.asb.companion.data.parseChat
import local.asb.companion.net.AsbApi
import local.asb.companion.net.AsbError
import local.asb.companion.ui.ChatEntry
import local.asb.companion.ui.chatEntries
import local.asb.companion.ui.chatRunAnnotated
import local.asb.companion.ui.chatRunLabel
import local.asb.companion.ui.chatRunSpeech
import local.asb.companion.ui.fileSizeText
import local.asb.companion.ui.moreText
import local.asb.companion.ui.activityColorsOf
import local.asb.companion.ui.toolRowSpeech
import local.asb.companion.ui.toolRowText
import local.asb.companion.ui.toolStatusIsError
import local.asb.companion.ui.toolStatusWord
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

// The tool items and attachments of the phone chat (contract T, Android): the parser, the run grouping, and the request paths.
class ChatToolsTest {
    private lateinit var tls: TlsTestServer
    private val server: MockWebServer get() = tls.server

    @Before fun start() { tls = TlsTestServer.start("ASB tools test") }

    @After fun stop() = tls.shutdown()

    private fun api() = tls.api()

    private fun parsed(body: String) = parseChat(AsbJson.parseToJsonElement(body))

    // ---------- Hello and the request path ----------

    @Test fun helloCarriesTheToolAndFileFlagsAndAnOlderOneHasNone() {
        val older = AsbJson.decodeFromString<Hello>("""{"api":1}""")
        assertFalse(older.chatTools)
        assertFalse(older.files)
        val fresh = AsbJson.decodeFromString<Hello>("""{"api":1,"chatTools":true,"files":true}""")
        assertTrue(fresh.chatTools)
        assertTrue(fresh.files)
    }

    @Test fun chatAsksWithToolsOnlyWhenHelloSaysSo() = runBlocking {
        server.enqueue(MockResponse().setBody("""{"api":1,"deviceId":"0123456789ab","chatTools":true}"""))
        server.enqueue(MockResponse().setBody("""{"turns":[],"more":false}"""))
        val client = api()
        assertTrue(client.chat("cl/1", "", tools = client.hello("").chatTools) is AsbApi.ChatResult.Shown)
        assertEquals("/phone/v1/hello", server.takeRequest().path)
        assertEquals("/phone/v1/threads/cl%2F1/chat?limit=30&tools=1", server.takeRequest().path)
    }

    @Test fun chatKeepsTheEtagOfA200AndSendsItOnTheNextCallForA304() = runBlocking {
        // The first call sends no tag; a 200 gives the tag, and the next call sends it and takes the 304.
        server.enqueue(MockResponse().setHeader("ETag", "W/\"40-1000-30-0\"").setBody("""{"turns":[],"more":false}"""))
        server.enqueue(MockResponse().setResponseCode(304))
        val client = api()
        val first = client.chat("cl/1", "")
        assertTrue(first is AsbApi.ChatResult.Shown)
        assertEquals("W/\"40-1000-30-0\"", (first as AsbApi.ChatResult.Shown).etag)
        val firstRequest = server.takeRequest()
        assertEquals("/phone/v1/threads/cl%2F1/chat?limit=30", firstRequest.path)
        assertNull(firstRequest.getHeader("If-None-Match"))
        assertEquals(AsbApi.ChatResult.NotModified, client.chat("cl/1", "", etag = (first as AsbApi.ChatResult.Shown).etag))
        assertEquals("W/\"40-1000-30-0\"", server.takeRequest().getHeader("If-None-Match"))
        // A 200 again replaces the reply and its tag; a 200 without a tag drops it.
        server.enqueue(MockResponse().setHeader("ETag", "W/\"50-2000-30-0\"").setBody("""{"turns":[],"more":false}"""))
        assertEquals("W/\"50-2000-30-0\"", (client.chat("cl/1", "") as AsbApi.ChatResult.Shown).etag)
        server.enqueue(MockResponse().setBody("""{"turns":[],"more":false}"""))
        assertNull((client.chat("cl/1", "") as AsbApi.ChatResult.Shown).etag)
    }

    @Test fun anOlderPcAsksTheSamePathAsBefore() = runBlocking {
        // No chatTools flag, then a failed hello: both keep tools=1 off, so the path is exactly today's.
        server.enqueue(MockResponse().setBody("""{"api":1,"deviceId":"0123456789ab"}"""))
        server.enqueue(MockResponse().setBody("""{"turns":[],"more":false}"""))
        server.enqueue(MockResponse().setResponseCode(500).setBody("{}"))
        server.enqueue(MockResponse().setBody("""{"turns":[],"more":false}"""))
        val client = api()
        client.chat("cl/1", "", tools = try { client.hello("").chatTools } catch (_: AsbError) { false })
        server.takeRequest()
        assertEquals("/phone/v1/threads/cl%2F1/chat?limit=30", server.takeRequest().path)
        client.chat("cl/1", "", tools = try { client.hello("").chatTools } catch (_: AsbError) { false })
        server.takeRequest()
        assertEquals("/phone/v1/threads/cl%2F1/chat?limit=30", server.takeRequest().path)
    }

    @Test fun theDefaultChatRequestKeepsItsExactPath() = runBlocking {
        server.enqueue(MockResponse().setBody("""{"turns":[],"more":false}"""))
        api().chat("m:aaaaaaaaaaaaaaaa:claude-desktop-code:1", "")
        assertEquals("/phone/v1/threads/m:aaaaaaaaaaaaaaaa:claude-desktop-code:1/chat?limit=30",
            server.takeRequest().path)
    }

    // ---------- The parser ----------

    @Test fun toolItemsParseWithTheirStateAndAMoreItemParsesAsACount() {
        val chat = parsed("""{"turns":[""" +
            """{"role":"tool","name":"Bash","label":"Run the tests","state":"done","atMs":10},""" +
            """{"role":"tool","name":"Read","label":"android/README.md","state":"failed","atMs":11},""" +
            """{"role":"tool","name":"Grep","label":"pattern","state":"running","atMs":12},""" +
            """{"role":"tool","name":"Edit","label":"src/a.mjs","state":"stopped","atMs":13},""" +
            """{"role":"tool","more":7}],"more":false}""")!!
        assertEquals(listOf("tool", "tool", "tool", "tool", "tool"), chat.turns.map { it.role })
        assertEquals(ChatTurn("tool", "Bash", "Run the tests", 10, false, state = "done"), chat.turns[0])
        assertEquals(ChatTurn("tool", "Read", "android/README.md", 11, false, state = "failed"), chat.turns[1])
        assertEquals(ChatTurn("tool", "", "", 0, false, more = 7), chat.turns[4])
    }

    @Test fun aToolItemThatBreaksARuleIsDroppedAndTheReplyStays() {
        val chat = parsed("""{"turns":[""" +
            """{"role":"tool","name":"","label":"x","state":"done","atMs":1},""" +
            """{"role":"tool","name":"Bash","label":"x","state":"working","atMs":1},""" +
            """{"role":"tool","name":"Bash","label":"x","state":"done"},""" +
            """{"role":"tool","name":"Bash","state":"done","atMs":1},""" +
            """{"role":"tool","more":0},""" +
            """{"role":"tool","more":-3},""" +
            """{"role":"tool","more":"4"},""" +
            """{"role":"user","text":"Kept","atMs":2,"cut":false}],"more":false}""")!!
        assertEquals(listOf("Kept"), chat.turns.map { it.text })
    }

    @Test fun attachmentsParseUnderAPhoneTurnAndBadEntriesDrop() {
        val chat = parsed("""{"turns":[{"role":"user","text":"Look","atMs":1,"cut":false,"fromPhone":true,""" +
            """"attachments":[{"name":"photo.jpg","size":1258291},{"name":"","size":2},{"name":"a.pdf","size":-1},""" +
            """{"name":"b.txt","size":0},{"name":"c.png","size":1},{"name":"d.png,","size":2}]}],"more":false}""")!!
        assertEquals(listOf(ChatAttachment("photo.jpg", 1258291), ChatAttachment("b.txt", 0), ChatAttachment("c.png", 1),
            ChatAttachment("d.png,", 2)), chat.turns[0].attachments)
        assertTrue(chat.turns[0].fromPhone)
        // No attachments field keeps the turn as before.
        assertTrue(parsed("""{"turns":[{"role":"user","text":"T","atMs":1,"cut":false}],"more":false}""")!!.turns[0]
            .attachments.isEmpty())
    }

    @Test fun anAttachmentListOverFourKeepsTheFirstFour() {
        val items = (1..6).joinToString(",") { """{"name":"f$it","size":$it}""" }
        val chat = parsed("""{"turns":[{"role":"user","text":"T","atMs":1,"cut":false,"attachments":[$items]}],"more":false}""")!!
        assertEquals(listOf("f1", "f2", "f3", "f4"), chat.turns[0].attachments.map { it.name })
    }

    @Test fun todaysRepliesParseExactlyAsBefore() {
        val chat = parsed("""{"turns":[{"role":"user","text":"Ask","atMs":1,"cut":false}],"more":true}""")!!
        assertEquals(ChatTurn("user", "", "Ask", 1, false), chat.turns[0])
        assertNull(parsed("""{"turns":[]}"""))
    }

    // ---------- The grouping ----------

    private fun tool(name: String, atMs: Long, state: String = "done") = ChatTurn("tool", name, "", atMs, false, state = state)
    private fun text(role: String, atMs: Long) = ChatTurn(role, "", "T", atMs, false)

    @Test fun aRunBetweenTextTurnsGroupsAndSingleItemsStayRows() {
        val entries = chatEntries(listOf(text("user", 1), tool("Bash", 2), text("assistant", 3), tool("Read", 4),
            tool("Grep", 5), tool("Edit", 6), text("user", 7)))
        assertEquals(listOf("Text", "Tools", "Text", "Tools", "Text"), entries.map {
            if (it is ChatEntry.Text) "Text" else "Tools"
        })
        assertEquals(ChatEntry.Tools(listOf(tool("Read", 4), tool("Grep", 5), tool("Edit", 6)), 3, 0, 0, 4), entries[3])
        // A single item is still a run entry of size 1; the screen shows it as a row.
        assertEquals(1, (entries[1] as ChatEntry.Tools).count)
    }

    @Test fun theRunCountAddsTheMoreItemAndTheFailedCount() {
        val run = listOf(tool("Bash", 1), tool("Read", 2, state = "failed"), tool("Grep", 3, state = "stopped"),
            ChatTurn("tool", "", "", 0, false, more = 9))
        val entry = chatEntries(run).single() as ChatEntry.Tools
        assertEquals(12, entry.count)
        assertEquals(1, entry.failed)
        assertEquals(1, entry.stopped)
        assertEquals(1, entry.key)
        assertEquals("12 tool calls, 1 failed, 1 stopped", chatRunLabel(entry.count, entry.failed, entry.stopped))
    }

    @Test fun theCollapsedLineAndItsSpeechWords() {
        assertEquals("5 tool calls", chatRunLabel(5, 0, 0))
        assertEquals("5 tool calls, 1 failed", chatRunLabel(5, 1, 0))
        assertEquals("2 tool calls, 2 failed", chatRunLabel(2, 2, 0))
        assertEquals("1 tool call", chatRunLabel(1, 0, 0))
        assertEquals("5 tool calls, collapsed", chatRunSpeech(5, 0, 0, false))
        assertEquals("5 tool calls, 1 failed, 2 stopped, expanded", chatRunSpeech(5, 1, 2, true))
        assertEquals("and 7 more", moreText(7))
    }

    @Test fun theOpenKeyIsTheFirstAtMsSoAPollThatAddsAnItemKeepsItOpen() {
        val before = chatEntries(listOf(text("user", 1), tool("Bash", 2), tool("Read", 3)))
        val after = chatEntries(listOf(text("user", 1), tool("Bash", 2), tool("Read", 3), tool("Grep", 4)))
        val first = (before[1] as ChatEntry.Tools).key
        val later = (after[1] as ChatEntry.Tools).key
        assertEquals(first, later)
        assertEquals(2, (before[1] as ChatEntry.Tools).count)
        assertEquals(3, (after[1] as ChatEntry.Tools).count)
        // A run open under that key still matches the new run.
        val open = setOf(first)
        assertTrue(later in open)
    }

    @Test fun aFileSizeReadsAsANameAndSize() {
        assertEquals("800 B", fileSizeText(800))
        assertEquals("2 KB", fileSizeText(2048))
        assertEquals("1.2 MB", fileSizeText(1_258_291))
    }

    @Test fun toolStatusWordsNameRunningFailedAndStoppedAndMarkOnlyFailedAsError() {
        assertEquals("Running", toolStatusWord("running"))
        assertEquals("Last seen running", toolStatusWord("running", stale = true))
        assertEquals("Failed", toolStatusWord("failed", stale = true))
        val running = ChatTurn("tool", "Grep", "", 1, false, state = "running")
        assertEquals("Grep, Last seen running", toolRowSpeech(running, stale = true))
        assertEquals("Failed", toolStatusWord("failed"))
        assertNull(toolStatusWord("done"))
        assertEquals("Stopped", toolStatusWord("stopped"))
        assertFalse(toolStatusIsError("stopped"))
        assertTrue(toolStatusIsError("failed"))
        assertFalse(toolStatusIsError("running"))
        assertFalse(toolStatusIsError("done"))
    }
}
