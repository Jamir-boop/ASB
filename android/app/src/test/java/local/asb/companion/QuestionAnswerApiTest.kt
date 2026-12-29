package local.asb.companion

import kotlinx.coroutines.runBlocking
import local.asb.companion.data.PhoneAnswer
import local.asb.companion.net.AnswerReply
import local.asb.companion.net.AsbError
import local.asb.companion.net.ROUTE_NOT_AVAILABLE
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.SocketPolicy
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Before
import org.junit.Test

/** The answer route: the exact body, and the reply of each status. */
class QuestionAnswerApiTest {
    private lateinit var tls: TlsTestServer
    private val server: MockWebServer get() = tls.server
    private val requestId = "0123456789abcdef0123456789abcdef"

    @Before fun start() { tls = TlsTestServer.start("ASB answer test") }

    @After fun stop() = tls.shutdown()

    private fun api() = tls.api()

    private fun reply(code: Int, error: String) = MockResponse().setResponseCode(code).setBody("""{"error":"$error"}""")

    @Test fun theBodyHasOneItemPerQuestionInOrderWithTheLabelsAsReceived() = runBlocking {
        server.enqueue(MockResponse().setBody("""{"answered":true}"""))
        val answers = listOf(
            PhoneAnswer(listOf(" Keep it ")),
            PhoneAnswer(listOf("Tests", "Docs")),
            PhoneAnswer(emptyList(), "Ask \"me\"\nlater"),
            PhoneAnswer(listOf("Lint"), "and the build"),
        )
        assertEquals(AnswerReply.Sent, api().answer("cl/1", requestId, answers, ""))
        val request = server.takeRequest()
        assertEquals("POST", request.method)
        assertEquals("/phone/v1/threads/cl%2F1/answer", request.path)
        assertEquals("""{"requestId":"$requestId","answers":[{"selected":[" Keep it "]},{"selected":["Tests","Docs"]},""" +
            """{"selected":[],"other":"Ask \"me\"\nlater"},{"selected":["Lint"],"other":"and the build"}]}""",
            request.body.readUtf8())
    }

    @Test fun eachReplyMapsToItsState() = runBlocking {
        val one = listOf(PhoneAnswer(listOf("Yes")))
        server.enqueue(reply(409, "This question is closed."))
        assertEquals(AnswerReply.Closed, api().answer("one", requestId, one, ""))
        server.enqueue(reply(409, "This request is closed."))
        assertEquals(AnswerReply.Closed, api().answer("one", requestId, one, ""))
        // Any other 409 text of a hook question stays on the card in the PC's words.
        val noForm = "agy shows no answer form. Answer or press Esc in the agy window on the PC."
        server.enqueue(reply(409, noForm))
        assertEquals(AnswerReply.Text(noForm), api().answer("one", requestId, one, ""))
        server.enqueue(reply(400, "Invalid answer."))
        assertEquals(AnswerReply.Refused, api().answer("one", requestId, one, ""))
        server.enqueue(reply(404, ROUTE_NOT_AVAILABLE))
        assertEquals(AnswerReply.Off, api().answer("one", requestId, one, ""))
        // Any other 404 is a row that is gone.
        server.enqueue(reply(404, "ASB session not found."))
        assertEquals(AnswerReply.Closed, api().answer("one", requestId, one, ""))
        server.enqueue(reply(500, "Cannot save the answer."))
        try { api().answer("one", requestId, one, ""); fail("Expected an error") }
        catch (cause: AsbError.Server) { assertEquals(500, cause.code); assertEquals("Cannot save the answer.", cause.message) }
    }

    @Test fun aNetworkErrorStaysTheOfflineError() = runBlocking {
        server.enqueue(MockResponse().setSocketPolicy(SocketPolicy.DISCONNECT_AT_START))
        try { api().answer("one", requestId, listOf(PhoneAnswer(listOf("Yes"))), ""); fail("Expected an error") }
        catch (cause: AsbError) { assertTrue(cause is AsbError.Offline) }
    }
}
