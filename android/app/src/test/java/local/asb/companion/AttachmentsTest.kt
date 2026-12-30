package local.asb.companion

import android.app.Application
import android.content.ContentProvider
import android.content.ContentValues
import android.database.MatrixCursor
import android.net.Uri
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import java.io.ByteArrayInputStream
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonPrimitive
import local.asb.companion.data.AsbJson
import local.asb.companion.data.Hello
import local.asb.companion.data.Thread
import local.asb.companion.net.AsbError
import local.asb.companion.net.MessageReply
import local.asb.companion.net.UploadReply
import local.asb.companion.net.encodeFileNameHeader
import local.asb.companion.ui.ATTACHMENT_TTL_MS
import local.asb.companion.ui.ATTACH_EMPTY_LINE
import local.asb.companion.ui.ATTACH_LIMIT_LINE
import local.asb.companion.ui.ATTACH_MISSING_ERROR
import local.asb.companion.ui.ATTACH_TOO_LARGE_LINE
import local.asb.companion.ui.ATTACH_UPLOAD_FAILED
import local.asb.companion.ui.Composer
import local.asb.companion.ui.ComposerStatus
import local.asb.companion.ui.MAX_ATTACHMENT_BYTES
import local.asb.companion.ui.PickedAttachment
import local.asb.companion.ui.readLimitedBytes
import local.asb.companion.ui.resolvePickedUri
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.After
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowContentResolver

// Contract F (Android): attachment limits, composer draft/upload state, 10-minute upload reuse, and upload/send HTTP routes.
class AttachmentsTest {
    private lateinit var tls: TlsTestServer
    private val server: MockWebServer get() = tls.server
    private val token = "t".repeat(43)
    private val fileId1 = "0123456789abcdef0123456789abcdef"
    private val fileId2 = "fedcba9876543210fedcba9876543210"
    private val msgId = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"

    @Before fun start() { tls = TlsTestServer.start("ASB files test") }

    @After fun stop() = tls.shutdown()

    private fun api() = tls.api(token = token)

    private fun item(key: String, name: String, size: Long = 128L, bytes: ByteArray = ByteArray(size.toInt().coerceIn(0, 64)) { 1 }) =
        PickedAttachment(key = key, name = name, size = size, readBytes = { bytes })

    @Test fun rowCanAttachAndHelloFilesParseAndOlderPcHasFalse() = runBlocking {
        assertTrue(AsbJson.decodeFromString<Thread>("""{"id":"cl/1","canMessage":true,"canAttach":true}""").canAttach)
        assertFalse(AsbJson.decodeFromString<Thread>("""{"id":"cl/1","canMessage":true}""").canAttach)
        assertTrue(AsbJson.decodeFromString<Hello>("""{"api":1,"files":true}""").files)
        assertFalse(AsbJson.decodeFromString<Hello>("""{"api":1}""").files)
        server.enqueue(MockResponse().setBody("""{"api":1,"deviceId":"0123456789ab","files":true}"""))
        assertTrue(api().hello("").files)
        server.enqueue(MockResponse().setBody("""{"api":1,"deviceId":"0123456789ab"}"""))
        assertFalse(api().hello("").files)
        server.enqueue(MockResponse().setResponseCode(500).setBody("{}"))
        assertFalse(try { api().hello("").files } catch (_: AsbError) { false })
    }

    @Test fun anyFileTypeAttachesAndTheSizeAndCountLimitsStay() {
        val names = listOf("plan.docx", "tool.py", "Makefile")
        val any = Composer().addAttachments(names.map { item(it, it) })
        assertEquals(names, any.attachments.map { it.name })
        assertEquals("", any.attachNote)

        val empty = Composer().addAttachments(listOf(item("2", "empty.txt", 0)))
        assertTrue(empty.attachments.isEmpty())
        assertEquals(ATTACH_EMPTY_LINE, empty.attachNote)

        val tooBig = Composer().addAttachments(listOf(item("3", "huge.png", MAX_ATTACHMENT_BYTES + 1)))
        assertTrue(tooBig.attachments.isEmpty())
        assertEquals(ATTACH_TOO_LARGE_LINE, tooBig.attachNote)

        // Exact 10 MiB is allowed; up to 4 files added, 5th rejected with a note.
        val five = (1..5).map { item("k$it", "f$it.png", if (it == 1) MAX_ATTACHMENT_BYTES else 512L) }
        val capped = Composer().addAttachments(five)
        assertEquals(listOf("f1.png", "f2.png", "f3.png", "f4.png"), capped.attachments.map { it.name })
        assertEquals(ATTACH_LIMIT_LINE, capped.attachNote)
    }

    @Test fun attachmentsEnableSendWithEmptyTextAndKeepUploadIdsForTenMinutes() {
        val empty = Composer(messageId = msgId)
        assertFalse(empty.canSend())
        val withFile = empty.addAttachments(listOf(item("k1", "photo.png", 2048L)))
        assertTrue(withFile.canSend())
        assertEquals(msgId, withFile.messageId)

        // Upload ID stays fresh for < 10 minutes, expires at 10 minutes.
        val uploaded = withFile.attachmentUploaded("k1", fileId1, 10_000L)
        assertTrue(uploaded.attachments.single().hasFreshUpload(10_000L + ATTACHMENT_TTL_MS - 1L))
        assertFalse(uploaded.attachments.single().hasFreshUpload(10_000L + ATTACHMENT_TTL_MS))

        // Failed upload keeps draft, chips, and already-uploaded IDs.
        val failed = uploaded.type("Look at this").sending().uploadFailed("Too many files. Try again in a minute.")
        assertEquals(ComposerStatus.Refused, failed.status)
        assertEquals("Look at this", failed.draft)
        assertEquals(fileId1, failed.attachments.single().uploadedId)
        assertEquals("Too many files. Try again in a minute.", failed.note(false))
        assertTrue(failed.canSend())

        // Empty server error uses the fallback upload failed line.
        assertEquals(ATTACH_UPLOAD_FAILED, uploaded.sending().uploadFailed("").note(false))

        // Refused with missing-file error clears uploadedId so retry re-uploads.
        val missing = uploaded.sending().replied(MessageReply.Refused(ATTACH_MISSING_ERROR))
        assertNull(missing.attachments.single().uploadedId)

        // Removing a chip after an attempt gives a new messageId and disables Send when draft is empty.
        val removed = missing.removeAttachment("k1")
        assertTrue(removed.attachments.isEmpty())
        assertFalse(removed.canSend())
        assertNotEquals(msgId, removed.messageId)

        // Sent clears both draft and attachments.
        val sent = uploaded.type("Note").sending().replied(MessageReply.Sent)
        assertEquals("", sent.draft)
        assertTrue(sent.attachments.isEmpty())
    }

    @Test fun readLimitedBytesEnforcesEmptyAndMaxSize() {
        assertNull(readLimitedBytes(ByteArrayInputStream(ByteArray(0)), 16))
        assertArrayEquals(byteArrayOf(1, 2, 3), readLimitedBytes(ByteArrayInputStream(byteArrayOf(1, 2, 3)), 3))
        assertNull(readLimitedBytes(ByteArrayInputStream(byteArrayOf(1, 2, 3, 4)), 3))
    }

    @Test fun uploadFilePostsRawBytesWithEncodedHeaderAndProgressAndMapsReplies() = runBlocking {
        assertEquals("my%20photo%20(1).png", encodeFileNameHeader("my photo (1).png"))
        assertEquals("caf%C3%A9.pdf", encodeFileNameHeader("café.pdf"))

        val payload = ByteArray(40_000) { (it % 251).toByte() }
        server.enqueue(MockResponse().setBody("""{"fileId":"$fileId1","name":"my photo (1).png","size":${payload.size}}"""))
        val progress = mutableListOf<Float>()
        val reply = api().uploadFile("", "my photo (1).png", payload) { progress += it }
        assertEquals(UploadReply.Uploaded(fileId1, "my photo (1).png", payload.size.toLong()), reply)
        assertTrue(progress.isNotEmpty())
        assertEquals(1f, progress.last(), 0.001f)

        val req = server.takeRequest()
        assertEquals("POST", req.method)
        assertEquals("/phone/v1/files", req.path)
        assertEquals("Bearer $token", req.getHeader("Authorization"))
        assertEquals("my%20photo%20(1).png", req.getHeader("X-ASB-File-Name"))
        assertEquals("application/octet-stream", req.getHeader("Content-Type"))
        assertArrayEquals(payload, req.body.readByteArray())

        // Error replies keep server error text and never leak the bearer token.
        for ((code, text) in listOf(
            413 to "The file is too large.",
            429 to "Too many files. Try again in a minute.",
            409 to "A file is being sent.",
            507 to "The phone files folder is full.",
            404 to "Route is not available.",
        )) {
            server.enqueue(MockResponse().setResponseCode(code).setBody("""{"error":"$text"}"""))
            assertEquals(UploadReply.Failed(text), api().uploadFile("", "a.png", byteArrayOf(1)))
        }
        server.enqueue(MockResponse().setResponseCode(400).setBody("""{"error":"bad $token"}"""))
        assertEquals(UploadReply.Failed("bad [removed]"), api().uploadFile("", "a.png", byteArrayOf(1)))
        server.enqueue(MockResponse().setBody("""{"fileId":"not-hex","name":"a.png","size":1}"""))
        assertEquals(UploadReply.Failed(), api().uploadFile("", "a.png", byteArrayOf(1)))
    }

    @Test fun sendMessageIncludesFilesOnlyWhenProvided() = runBlocking {
        server.enqueue(MockResponse().setBody("""{"sent":true}"""))
        assertEquals(MessageReply.Sent, api().sendMessage("cl/1", msgId, "", "", listOf(fileId1, fileId2)))
        val withFiles = server.takeRequest()
        val parsed = AsbJson.parseToJsonElement(withFiles.body.readUtf8()) as JsonObject
        assertEquals(msgId, parsed["messageId"]!!.jsonPrimitive.content)
        assertEquals("", parsed["text"]!!.jsonPrimitive.content)
        assertEquals(listOf(fileId1, fileId2), (parsed["files"] as JsonArray).map { it.jsonPrimitive.content })

        server.enqueue(MockResponse().setBody("""{"sent":true}"""))
        assertEquals(MessageReply.Sent, api().sendMessage("cl/1", msgId, "Plain", ""))
        val plain = AsbJson.parseToJsonElement(server.takeRequest().body.readUtf8()) as JsonObject
        assertFalse("files" in plain)
    }
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [36], application = Application::class)
class PickedFileNameTest {
    @Test fun aNameWithNoExtensionGetsTheOneOfItsTypeOrStaysAsItIs() {
        shadowOf(MimeTypeMap.getSingleton()).addExtensionMimeTypeMapping("pdf", "application/pdf")
        val types = mapOf("Report" to "application/pdf", "Invoice No. 5" to "application/pdf", "Makefile" to "application/x-made-up", "tool.py" to "application/pdf")
        ShadowContentResolver.registerProviderInternal("picked", object : ContentProvider() {
            override fun onCreate() = true
            override fun getType(uri: Uri) = types[uri.lastPathSegment]
            override fun query(uri: Uri, projection: Array<String>?, selection: String?, args: Array<String>?, order: String?) =
                MatrixCursor(arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE)).apply { addRow(arrayOf<Any?>(uri.lastPathSegment, 5)) }
            override fun insert(uri: Uri, values: ContentValues?): Uri? = null
            override fun delete(uri: Uri, selection: String?, args: Array<String>?) = 0
            override fun update(uri: Uri, values: ContentValues?, selection: String?, args: Array<String>?) = 0
        })
        val context = RuntimeEnvironment.getApplication()
        assertEquals(listOf("Report.pdf", "Invoice No. 5.pdf", "Makefile", "tool.py"),
            types.keys.map { resolvePickedUri(context, Uri.parse("content://picked/$it")).name })
    }
}
