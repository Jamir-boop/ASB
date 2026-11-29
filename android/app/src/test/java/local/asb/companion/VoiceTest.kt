package local.asb.companion

import java.net.InetAddress
import kotlinx.coroutines.runBlocking
import local.asb.companion.data.AsbJson
import local.asb.companion.data.Endpoint
import local.asb.companion.data.Hello
import local.asb.companion.net.AsbApi
import local.asb.companion.net.MemoryPaths
import local.asb.companion.net.VoiceReply
import local.asb.companion.net.pinnedClient
import local.asb.companion.net.sha256Hex
import local.asb.companion.net.voiceClient
import local.asb.companion.ui.Composer
import local.asb.companion.ui.MESSAGE_LIMIT
import local.asb.companion.ui.VOICE_FAILED_LINE
import local.asb.companion.ui.VOICE_MAX_MS
import local.asb.companion.ui.VOICE_NO_SPEECH
import local.asb.companion.ui.VOICE_PERMISSION_LINE
import local.asb.companion.ui.VoicePhase
import local.asb.companion.ui.VoiceState
import local.asb.companion.ui.deleteVoiceFile
import local.asb.companion.ui.voiceFile
import local.asb.companion.ui.voiceTime
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
import org.junit.After
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

// Voice V1: the pure state machine, the draft append, the one cache file, the transcribe request, and the hello flag.
class VoiceTest {
    @get:Rule val temp = TemporaryFolder()

    private lateinit var server: MockWebServer
    private lateinit var fingerprint: String
    private val token = "t".repeat(43)
    private val audio = ByteArray(64) { it.toByte() }

    @Before fun start() {
        val certificate = HeldCertificate.Builder().commonName("ASB voice test").ecdsa256().build()
        fingerprint = sha256Hex(certificate.certificate.encoded)
        server = MockWebServer().apply {
            useHttps(HandshakeCertificates.Builder().heldCertificate(certificate).build().sslSocketFactory(), false)
            start(InetAddress.getByName("127.0.0.1"), 0)
        }
    }

    @After fun stop() = server.shutdown()

    private fun api() = AsbApi(MemoryPaths(listOf(Endpoint("lan", "127.0.0.1"))), server.port, fingerprint, token)

    @Test fun theStateMachineGoesIdleRecordingTranscribingAndBack() {
        val idle = VoiceState()
        assertEquals(VoicePhase.Idle, idle.phase)
        // Only a recording goes to the upload, and only a recording shows a time.
        assertEquals(idle, idle.stop())
        assertEquals(idle, idle.drop())
        assertEquals(0L, idle.elapsedMs(1_000))
        val recording = idle.start(1_000)
        assertEquals(VoicePhase.Recording, recording.phase)
        assertEquals(3_000L, recording.elapsedMs(4_000))
        // The time never goes backwards and never passes the 4 min limit.
        assertEquals(0L, recording.elapsedMs(500))
        assertFalse(recording.atLimit(VOICE_MAX_MS))
        assertEquals(VOICE_MAX_MS, recording.elapsedMs(VOICE_MAX_MS + 60_000))
        assertTrue(recording.atLimit(VOICE_MAX_MS + 1_000))
        // Stop goes to the upload, and the upload ends in Idle or a note line.
        val transcribing = recording.stop()
        assertEquals(VoicePhase.Transcribing, transcribing.phase)
        assertEquals(VoicePhase.Idle, transcribing.done().phase)
        assertEquals(VoiceState(VoicePhase.Note, note = VOICE_PERMISSION_LINE),
            VoiceState().note(VOICE_PERMISSION_LINE))
        // A failure with no text shows the contract line.
        assertEquals(VOICE_FAILED_LINE, VoiceState().note("").note)
        // Leaving the screen drops the recording and everything else.
        assertEquals(VoicePhase.Idle, recording.drop().phase)
        assertEquals(VoicePhase.Idle, transcribing.drop().phase)
        assertEquals("0:05", voiceTime(5_000))
        assertEquals("4:00", voiceTime(VOICE_MAX_MS))
    }

    @Test fun theTranscriptGoesIntoTheDraftAfterASpaceAndWithinTheLimit() {
        val empty = Composer().append("Hello voice")
        assertEquals("Hello voice", empty.draft)
        assertTrue(empty.canSend())
        // The transcript never sends: the composer is Ready with a draft.
        assertEquals(empty.canSend(), empty.status == local.asb.companion.ui.ComposerStatus.Ready && empty.draft.isNotBlank())
        val typed = Composer().type("Draft text").append("Hello voice")
        assertEquals("Draft text Hello voice", typed.draft)
        // A draft at the limit keeps only what fits; a cut never splits a surrogate pair.
        val full = Composer().type("x".repeat(MESSAGE_LIMIT)).append(" more")
        assertEquals(MESSAGE_LIMIT, full.draft.codePointCount(0, full.draft.length))
        // A draft one short of the limit takes the space and no half of the astral pair after it.
        val astral = Composer().type("😀".repeat(MESSAGE_LIMIT - 1)).append("😀😀")
        assertEquals("😀".repeat(MESSAGE_LIMIT - 1) + " ", astral.draft)
        assertEquals(MESSAGE_LIMIT, astral.draft.codePointCount(0, astral.draft.length))
        // An edit after a Refused reply is still a new draft, so the append takes the same path.
        assertEquals(VoiceState().note(VOICE_NO_SPEECH).note, "No speech found.")
    }

    @Test fun theLeftoverRecordingFileIsOneFileInTheGivenDirAndItIsDeleted() {
        val file = voiceFile(temp.root)
        assertEquals("voice.m4a", file.name)
        file.writeBytes(audio)
        assertTrue(file.exists())
        deleteVoiceFile(temp.root)
        assertFalse(file.exists())
        // No file is no error.
        deleteVoiceFile(temp.root)
    }

    @Test fun theUploadPostsTheRawAudioAsMp4AndReadsTheText() = runBlocking {
        server.enqueue(MockResponse().setBody("""{"text":"Hello voice","cleaned":false}"""))
        val reply = api().transcribe("", audio)
        assertEquals(VoiceReply.Text("Hello voice", false), reply)
        val request = server.takeRequest()
        assertEquals("POST", request.method)
        assertEquals("/phone/v1/transcribe", request.path)
        assertEquals("audio/mp4", request.getHeader("Content-Type"))
        assertEquals("Bearer $token", request.getHeader("Authorization"))
        assertArrayEquals(audio, request.body.readByteArray())
        // A V2 cleaned reply keeps its flag; a missing `cleaned` is false.
        server.enqueue(MockResponse().setBody("""{"text":"Clean","cleaned":true}"""))
        assertEquals(VoiceReply.Text("Clean", true), api().transcribe("", audio))
        server.enqueue(MockResponse().setBody("""{"text":"Plain"}"""))
        assertEquals(VoiceReply.Text("Plain", false), api().transcribe("", audio))
    }

    @Test fun eachFailureShowsTheServerTextOrNothing() = runBlocking {
        for ((code, text) in listOf(
            429 to "Too many recordings. Try again in a minute.",
            409 to "A recording is being transcribed.",
            413 to "The recording is too long.",
            400 to "Invalid recording.",
            503 to "Voice input is busy. Try again in a minute.",
            502 to "Cannot turn the recording into text.",
            404 to "Route is not available.",
        )) {
            server.enqueue(MockResponse().setResponseCode(code).setBody("""{"error":"$text"}"""))
            assertEquals(code.toString(), VoiceReply.Failed(text), api().transcribe("", audio))
        }
        // A bad reply and a reply with no `text` string are failures with no text.
        server.enqueue(MockResponse().setBody("""{"text":7}"""))
        assertEquals(VoiceReply.Failed(), api().transcribe("", audio))
        server.enqueue(MockResponse().setBody("not json"))
        assertEquals(VoiceReply.Failed(), api().transcribe("", audio))
        server.enqueue(MockResponse().setBody("""{"cleaned":true}"""))
        assertEquals(VoiceReply.Failed(), api().transcribe("", audio))
        // A network error is a failure with no text: there is no retry with a stored recording.
        val offline = AsbApi(MemoryPaths(listOf(Endpoint("lan", "127.0.0.1"))), 1, fingerprint, token)
        assertEquals(VoiceReply.Failed(), offline.transcribe("", audio))
    }

    @Test fun onlyThisCallGetsTheHundredSecondReadTimeout() {
        val base = pinnedClient(fingerprint)
        assertEquals(35_000, base.readTimeoutMillis)
        val voice = voiceClient(base)
        assertEquals(100_000, voice.readTimeoutMillis)
        assertEquals(3_000, voice.connectTimeoutMillis)
        // The base client keeps its timeout.
        assertEquals(35_000, base.readTimeoutMillis)
    }

    @Test fun theHelloFlagTurnsTheMicOnAndAnOlderPcLeavesItOff() = runBlocking {
        assertTrue(AsbJson.decodeFromString<Hello>("""{"api":1,"transcribe":true}""").transcribe)
        assertFalse(AsbJson.decodeFromString<Hello>("""{"api":1}""").transcribe)
        server.enqueue(MockResponse().setBody("""{"api":1,"deviceId":"0123456789ab","transcribe":true}"""))
        assertTrue(api().transcribeAvailable(""))
        server.enqueue(MockResponse().setBody("""{"api":1,"deviceId":"0123456789ab"}"""))
        assertFalse(api().transcribeAvailable(""))
        // A failed hello turns the mic off rather than throwing.
        server.enqueue(MockResponse().setResponseCode(500).setBody("{}"))
        assertFalse(api().transcribeAvailable(""))
    }
}
