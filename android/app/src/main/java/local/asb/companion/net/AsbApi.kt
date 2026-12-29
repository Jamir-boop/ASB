package local.asb.companion.net

import java.io.IOException
import java.net.InetSocketAddress
import java.net.Proxy
import java.security.cert.CertificateException
import java.util.Locale
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import javax.net.ssl.SSLPeerUnverifiedException
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.joinAll
import kotlinx.coroutines.launch
import kotlinx.coroutines.selects.select
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.SerializationException
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.longOrNull
import kotlinx.serialization.json.add
import kotlinx.serialization.json.addJsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import local.asb.companion.data.ActivityUsage
import local.asb.companion.data.AsbJson
import local.asb.companion.data.ChatReply
import local.asb.companion.data.ConnectorInbox
import local.asb.companion.data.InboxAccount
import local.asb.companion.data.Dashboard
import local.asb.companion.data.Endpoint
import local.asb.companion.data.Engine
import local.asb.companion.data.ErrorReply
import local.asb.companion.data.Hello
import local.asb.companion.data.PairReply
import local.asb.companion.data.PairingInfo
import local.asb.companion.data.PhoneAnswer
import local.asb.companion.data.USAGE_PERIODS
import local.asb.companion.data.endpointLabel
import local.asb.companion.data.keptUsage
import local.asb.companion.data.orderEndpoints
import local.asb.companion.data.otherEngines
import local.asb.companion.data.parseChat
import okhttp3.Call
import okhttp3.Callback
import okhttp3.Connection
import okhttp3.EventListener
import okhttp3.HttpUrl
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import okio.BufferedSink

sealed class AsbError(message: String) : Exception(message) {
    /** [overlays] names the ZeroTier and Tailscale endpoints of the pairing, for the away-from-home hint. */
    class Offline(val overlays: List<String> = emptyList()) : AsbError(offlineMessage(overlays))
    data object NotPaired : AsbError("This phone was removed from ASB. Pair again.")
    data object Throttled : AsbError("Too many attempts. Wait one minute, then try again.")
    data object PinMismatch : AsbError("The ASB certificate does not match the paired PC. Check the fingerprint in ASB Preferences.")
    /** [code] is the HTTP status of an error reply, else 0. */
    class Server(message: String, val code: Int = 0) : AsbError(message)
}

/** What the PC did with an answer. Sent means that the hook on the PC has it, not that Claude took it: a PC answer can win. */
sealed class AnswerReply {
    data object Sent : AnswerReply()
    data object Closed : AnswerReply()
    data object Off : AnswerReply()
    data object Refused : AnswerReply()
    /** A newer request of the same kind replaced this one on the PC. */
    data object Replaced : AnswerReply()
    /** A 409 or 429 of a next-step answer: the server text, shown as it is. */
    data class Text(val message: String) : AnswerReply()
}

/** The phone's answer to an approval request: allow once, allow always where offered, or deny. */
enum class Decision { Allow, AllowAlways, Deny }

/** What the PC did with a message from the phone. Sent is the relay's `submitted` or `unknown`; the turn is the proof. */
sealed interface MessageReply {
    data object Sent : MessageReply
    /**
     * The send may have reached the session: a network error, a timeout, any 5xx, a 409 `This message is being sent.` (the
     * local in-flight mark), or a bad reply. The draft and its messageId stay, so Retry sends it once. [message] is the server
     * `error` when the reply had one, else empty.
     */
    data class Failed(val message: String = "") : MessageReply
    /** A 400, 404, 409, 413, or 429: the server `error` text, shown as it is, and the draft stays. */
    data class Refused(val message: String) : MessageReply
}

/** The 409 text of a send that is already in flight on the PC; the member's own in-flight text is the same. */
const val MESSAGE_IN_FLIGHT = "This message is being sent."

/** What a phone file upload gave: the stored ID, safe name, and byte size on the PC, or a failure text. */
sealed interface UploadReply {
    data class Uploaded(val fileId: String, val name: String, val size: Long) : UploadReply
    data class Failed(val message: String = "") : UploadReply
}

/** Percent-encodes UTF-8 bytes of a file name for `X-ASB-File-Name`, matching JavaScript `encodeURIComponent`. */
internal fun encodeFileNameHeader(name: String): String {
    val out = StringBuilder(name.length)
    for (byte in name.toByteArray(Charsets.UTF_8)) {
        val u = byte.toInt() and 0xff
        val safe = u in 'A'.code..'Z'.code || u in 'a'.code..'z'.code || u in '0'.code..'9'.code ||
            u == '-'.code || u == '_'.code || u == '.'.code || u == '!'.code || u == '~'.code ||
            u == '*'.code || u == '\''.code || u == '('.code || u == ')'.code
        if (safe) out.append(u.toChar()) else out.append(String.format(Locale.US, "%%%02X", u))
    }
    return out.toString()
}

// The gateway text of a route that the PC switches turned off; every other 404 means the row is gone.
const val ROUTE_NOT_AVAILABLE = "Route is not available."

/** The PC's 409 text for an answer to a request that a newer request of the same kind and session replaced. */
const val REPLACED_REQUEST = "Replaced by a newer request."

/** The 409 texts of a hook question or approval that the PC closed. */
private val HOOK_CLOSED_TEXTS = setOf("This question is closed.", "This request is closed.")

// The gateway text of a row that has no chat to show (a member row, another provider, an unknown ID).
const val NO_CHAT = "No chat for this session."

// An engine without the activity routes answers 404.
const val OLDER_ENGINE = "This PC runs an older ASB. Update ASB on the PC to see usage."

fun offlineMessage(overlays: List<String>): String =
    if (overlays.isEmpty()) "Could not reach ASB. Check the PC and Wi-Fi, then try again."
    else "Could not reach ASB. Check the PC and Wi-Fi. Away from home? Turn on ${overlays.joinToString(" or ")} on this phone."

/** The addresses of the PC and the one that answered last; the Store keeps them for the paired PC. */
interface Paths {
    var endpoints: List<Endpoint>
    var current: Endpoint?
}

class MemoryPaths(override var endpoints: List<Endpoint>, override var current: Endpoint? = null) : Paths

/** The other engines of the group and the one that answered last ("" is the paired engine); the Store keeps them. */
interface Engines {
    var list: List<Engine>
    var current: String
    var endpoint: Endpoint?
}

class MemoryEngines(override var list: List<Engine> = emptyList(), override var current: String = "",
    override var endpoint: Endpoint? = null) : Engines

sealed interface DashboardResult {
    /** [engine] is the engine that answered ("" is the paired one); actions on these rows go to it. */
    data class Fetched(val dashboard: Dashboard, val etag: String?, val engine: String = "") : DashboardResult
    data object NotModified : DashboardResult
}

// The next address of a GET starts this long after the one before it, or at once when that one fails.
private const val NEXT_ADDRESS_MS = 300L

/**
 * A GET tries the current engine, then the paired engine, then the other engines of the group. The endpoints of one engine
 * race for the connection ([race]), and the first that answers becomes current. A GET that names its engine (an open chat, Usage)
 * goes only there and does not make it current. An authenticated POST goes only to the first endpoint of one engine and is never
 * sent again to another one, so an action cannot run twice. The pairing POST (no token) tries every endpoint of its link in
 * order. [checkPreferred] brings the phone back to the paired PC and the home network.
 */
class AsbApi(
    private val paths: Paths,
    private val port: Int,
    private val fingerprint: String,
    private val token: String = "",
    private val engines: Engines = MemoryEngines(),
    private val clock: () -> Long = System::currentTimeMillis,
    private val nextAddressMs: Long = NEXT_ADDRESS_MS,
    private val onNotPaired: () -> Unit = {},
) {
    private val client = pinnedClient(fingerprint)
    private val fileUpload = client.newBuilder().readTimeout(100, TimeUnit.SECONDS).writeTimeout(65, TimeUnit.SECONDS).build()
    @Volatile private var checkedAtMs: Long? = null

    /** The endpoint that answered last on the current engine, or null before the first answer on this network. */
    val endpoint: Endpoint? get() = if (engines.current.isEmpty()) paths.current else engines.endpoint

    /**
     * A POST tries one address only. After a network change no address has answered yet, so it lets the list read that holds
     * [listLock] find one; with a known address it does not wait.
     */
    suspend fun awaitAddress(listLock: Mutex) { if (endpoint == null) listLock.withLock {} }

    /** The engine that answered last; "" is the paired engine. */
    val engine: String get() = engines.current

    /** The name of another engine of the group; null for the paired engine or an unknown ID. */
    fun engineName(id: String): String? = if (id.isEmpty()) null else engines.list.firstOrNull { it.machineId == id }?.name

    companion object {
        // The last hello of each engine, kept for the process: every screen builds its own AsbApi, so none starts with a hello.
        private val knownHellos = ConcurrentHashMap<String, Hello>()

        private class KnownUsage(val report: ActivityUsage, val etag: String?)

        // The last usage report of each engine and period with its ETag, in memory only.
        private val knownUsages = ConcurrentHashMap<String, KnownUsage>()

        /** Unpair: nothing of the old pairing stays. */
        fun forgetUsage() = knownUsages.clear()

        // The address that answered last on each other engine, by machine ID: the saved engine can change to the paired PC while the
        // screen still shows rows of the other one, and a POST for those rows tries one address only.
        private val lastAddresses = ConcurrentHashMap<String, Endpoint>()

        /** A network change or an unpair: no address of another engine has answered yet. */
        fun forgetAddresses() = lastAddresses.clear()

        // A check outlives the read that started it; each one ends with the timeouts of its connections.
        private val checks = CoroutineScope(SupervisorJob() + Dispatchers.IO)

        suspend fun pair(info: PairingInfo, deviceName: String): PairReply {
            val api = AsbApi(MemoryPaths(info.addresses), info.port, info.fingerprint)
            val body = buildJsonObject { put("code", info.code); put("deviceName", deviceName) }
            val response = api.request("pair", body = body.toString(), authenticated = false, secret = info.code)
            val reply = decode<PairReply>(response.body)
            if (reply.api != 1 || !reply.deviceId.matches(Regex("[0-9a-f]{12}")) ||
                !reply.token.matches(Regex("[A-Za-z0-9_-]{43}"))) invalidReply()
            return reply
        }

        private inline fun <reified T> decode(body: String): T = try {
            AsbJson.decodeFromString<T>(body)
        } catch (_: SerializationException) {
            invalidReply()
        }

        private fun invalidReply(): Nothing = throw AsbError.Server("ASB sent an invalid response. Try again.")
    }

    /** The hello that [hello] last read from [engine] ("" is the paired PC), or null before the first one; it is as old as that read. */
    fun knownHello(engine: String): Hello? = knownHellos["$fingerprint/$engine"]

    /** Reads hello from [engine] only; null tries engines in order and updates saved endpoints and the engine list. */
    suspend fun hello(engine: String? = null): Hello {
        val response = request("hello", only = engine)
        val reply = validHello(response.body) ?: invalidReply()
        knownHellos["$fingerprint/${response.engine}"] = reply
        if (engine == null) {
            // Only the paired PC gives the addresses of the pairing; another engine lists its own.
            if (response.engine.isEmpty()) {
                val fresh = orderEndpoints(reply.addresses)
                if (fresh.isNotEmpty() && fresh != paths.endpoints) {
                    paths.endpoints = fresh
                    if (paths.current !in fresh) paths.current = null
                }
            }
            val list = otherEngines(reply.engines, fingerprint)
            if (list != engines.list) {
                engines.list = list
                if (engines.current.isNotEmpty() && list.none { it.machineId == engines.current }) useEngine("", null)
            }
        }
        return reply
    }

    /** A hello to one engine only, which changes no current value or list; true when it answers as ASB. */
    suspend fun probe(engine: String): Boolean = try {
        validHello(request("hello", only = engine, probe = true).body) != null
    } catch (cause: AsbError) {
        false
    }

    private fun validHello(body: String): Hello? = try {
        AsbJson.decodeFromString<Hello>(body).takeIf { it.api == 1 && it.deviceId.matches(Regex("[0-9a-f]{12}")) }
    } catch (_: SerializationException) {
        null
    }

    suspend fun dashboard(etag: String? = null, force: Boolean = false, etagEngine: String = "",
                          archived: Boolean = false): DashboardResult {
        val response = request("dashboard", etag = etag, etagEngine = etagEngine, force = force, allowNotModified = true,
            query = if (archived) mapOf("archived" to "1") else emptyMap())
        return if (response.code == 304) DashboardResult.NotModified
        // The list keys need unique row IDs; an engine with a reader bug can send a row twice. Keep the first.
        // A board of hundreds of rows takes tens of milliseconds to decode, so the callers on Main do not wait for it.
        else DashboardResult.Fetched(withContext(Dispatchers.Default) {
            decode<Dashboard>(response.body).let { it.copy(threads = it.threads.distinctBy { row -> row.id }) }
        },
            // Only a full 200 reply gives a snapshot to keep.
            response.etag.takeIf { response.code == 200 }, response.engine)
    }

    suspend fun connectorInbox(engine: String): List<InboxAccount> = try {
        val reply = request("connector", "inbox", only = engine)
        decode<ConnectorInbox>(reply.body).accounts.filter { it.waiting > 0 && it.label.isNotBlank() }
    } catch (cause: AsbError.Server) {
        if (cause.code == 404 || cause.code == 403) emptyList() else throw cause
    }

    suspend fun action(id: String, action: String, body: String = "{}", engine: String = ""): JsonObject {
        if (id.isEmpty() || id == "." || id == "..") throw AsbError.Server("Invalid session ID.")
        if (action !in setOf("open", "mark-read", "mark-unread", "pin", "unpin", "move-pin",
            "discard-result", "keep-result", "drawer-in", "drawer-out", "mute", "unmute")) throw AsbError.Server("Invalid ASB action.")
        val parsed = try { AsbJson.parseToJsonElement(body) } catch (_: SerializationException) { null }
        if (parsed !is JsonObject) throw AsbError.Server("Invalid action body.")
        return decode<JsonObject>(request("threads", id, action, body = body, only = engine).body)
    }

    /** Answers the open question [requestId] of row [id] on [engine]; other errors than the mapped replies are thrown. */
    suspend fun answer(id: String, requestId: String, answers: List<PhoneAnswer>, engine: String,
                       nextStep: Boolean = false): AnswerReply {
        val body = buildJsonObject {
            put("requestId", requestId)
            putJsonArray("answers") {
                for (answer in answers) addJsonObject {
                    putJsonArray("selected") { answer.selected.forEach { add(it) } }
                    answer.other?.let { put("other", it) }
                }
            }
        }
        return postAnswer(id, body, engine, nextStep)
    }

    /** Allows or denies the open approval [requestId] of row [id] on [engine]; [note] goes only with a deny and only when not blank. */
    suspend fun decide(id: String, requestId: String, decision: Decision, note: String?, engine: String): AnswerReply {
        val body = buildJsonObject {
            put("requestId", requestId)
            put("decision", when (decision) {
                Decision.Allow -> "allow"
                Decision.AllowAlways -> "allow_always"
                Decision.Deny -> "deny"
            })
            note?.takeIf { decision == Decision.Deny && it.isNotBlank() }?.let { put("note", it) }
        }
        return postAnswer(id, body, engine)
    }

    private suspend fun postAnswer(id: String, body: JsonObject, engine: String, nextStep: Boolean = false): AnswerReply {
        if (id.isEmpty() || id == "." || id == "..") throw AsbError.Server("Invalid session ID.")
        return try {
            request("threads", id, "answer", body = body.toString(), only = engine, keepThrottled = nextStep)
            AnswerReply.Sent
        } catch (cause: AsbError.Server) {
            when (cause.code) {
                // A next-step answer has more 409 causes than a closed one (already answered, no live session), and its
                // 429 has its own words: the PC's text fits them all. A hook kind is Closed only for the two closed texts;
                // any other 409 text (for example agy shows no answer form) stays on the card in the PC's words.
                409 -> if (cause.message == REPLACED_REQUEST) AnswerReply.Replaced
                    else if (nextStep) AnswerReply.Text(cause.message ?: "")
                    else cause.message?.takeIf { it.isNotEmpty() && it !in HOOK_CLOSED_TEXTS }?.let { AnswerReply.Text(it) }
                        ?: AnswerReply.Closed
                429 -> if (nextStep) AnswerReply.Text(cause.message ?: "") else throw cause
                400 -> AnswerReply.Refused
                404 -> if (cause.message == ROUTE_NOT_AVAILABLE) AnswerReply.Off else AnswerReply.Closed
                else -> throw cause
            }
        }
    }

    suspend fun setPersistentUnread(value: Boolean, engine: String = "") {
        val body = buildJsonObject { put("persistentUnread", value) }
        request("settings", "unread", body = body.toString(), only = engine)
    }

    /** The last report of exactly this [period] and [engine] in this process, or null; [activityUsage] reads a new one. */
    fun knownUsage(period: String, engine: String): ActivityUsage? = knownUsages["$fingerprint/$engine/$period"]?.report

    /** The usage report; it is the same object as [knownUsage] when only its time changed. */
    suspend fun activityUsage(period: String, engine: String): ActivityUsage {
        if (period !in USAGE_PERIODS) throw AsbError.Server("Invalid period.")
        val key = "$fingerprint/$engine/$period"
        val known = knownUsages[key]
        val response = try {
            request("activity", "usage", query = mapOf("period" to period), only = engine, notFound = OLDER_ENGINE,
                etag = known?.etag, etagEngine = engine, allowNotModified = known != null)
        } catch (cause: AsbError.Server) {
            // An older gateway answers period=all with HTTP 400.
            if (period == "all" && cause.message == "Invalid period.") throw AsbError.Server("This PC runs an older ASB. Update ASB on the PC to see All time.")
            throw cause
        }
        if (known != null && response.code == 304) return known.report
        // A large reply takes tens of milliseconds to parse.
        val report = withContext(Dispatchers.Default) { keptUsage(known?.report, decode<ActivityUsage>(response.body)) }
        knownUsages[key] = KnownUsage(report, response.etag.takeIf { response.code == 200 })
        return report
    }

    /** What the chat route gave: [Shown] with the reply, [NotModified] for an unchanged log, or the reason there is none. */
    sealed interface ChatResult {
        data class Shown(val reply: ChatReply, val etag: String? = null) : ChatResult
        /** The PC answered 304: the shown turns are still current, so the screen keeps them as they are. */
        data object NotModified : ChatResult
        /** The PC switch Send message text to phones is off. */
        data object Off : ChatResult
        /** The row has no readable chat. */
        data object NoChat : ChatResult
        data object Failed : ChatResult
    }

    /**
     * The newest [limit] turns of the chat of row [id] on [engine]; [tools] adds `tools=1`, so the reply has the tool items too.
     * 404 `Route is not available.` is the PC switch off; 404 `No chat for this session.` is a row with no chat; every other error
     * is Failed. The reply stays in memory.
     */
    suspend fun chat(id: String, engine: String, limit: Int = 30, tools: Boolean = false, etag: String? = null,
                     before: String? = null): ChatResult {
        if (id.isEmpty() || id == "." || id == "..") return ChatResult.NoChat
        // An older PC refuses an unknown query with 400, so `tools=1` goes only while its hello had `chatTools`.
        val query = buildMap {
            put("limit", limit.coerceIn(1, 30).toString())
            if (tools) put("tools", "1")
            if (before != null) put("before", before)
        }
        val response = try {
            // The tag belongs to this thread's chat path (`cl/1` reaches it as `cl%2F1`), so another chat never gets it.
            val segment = java.net.URLEncoder.encode(id, "UTF-8").replace("+", "%20").replace("*", "%2A").replace("%7E", "~")
            request("threads", id, "chat", query = query, only = engine, etag = etag.takeIf { before == null }, etagEngine = engine,
                etagPath = "/phone/v1/threads/$segment/chat", allowNotModified = before == null, singleAttempt = before != null)
        } catch (cause: AsbError.Server) {
            return when {
                cause.code != 404 -> ChatResult.Failed
                cause.message == ROUTE_NOT_AVAILABLE -> ChatResult.Off
                cause.message == NO_CHAT -> ChatResult.NoChat
                else -> ChatResult.Failed
            }
        } catch (_: AsbError) {
            return ChatResult.Failed
        }
        // An unchanged log: the shown turns stay, and the size read is skipped.
        if (response.code == 304) return ChatResult.NotModified
        val reply = try { withContext(Dispatchers.Default) { parseChat(AsbJson.parseToJsonElement(response.body)) } }
            catch (_: SerializationException) { null }
        return if (reply != null) ChatResult.Shown(reply, response.etag.takeIf { response.code == 200 }) else ChatResult.Failed
    }

    private data class Reply(val code: Int, val body: String, val etag: String?, val engine: String = "")

    /**
     * Uploads one raw file to `POST phone/v1/files` on [engine] with percent-encoded `X-ASB-File-Name`, reporting upload
     * progress (0f..1f) as chunks write. Never retried, and never saved or logged by the client.
     */
    suspend fun uploadFile(engine: String, fileName: String, bytes: ByteArray,
                           onProgress: (Float) -> Unit = {}): UploadReply = withContext(Dispatchers.IO) {
        if (bytes.isEmpty()) return@withContext UploadReply.Failed("Invalid file.")
        val target = target(engine) ?: return@withContext UploadReply.Failed()
        val endpoint = target.endpoints.firstOrNull() ?: return@withContext UploadReply.Failed()
        val encodedName = encodeFileNameHeader(fileName)
        if (encodedName.isEmpty() || encodedName.length > 1024) return@withContext UploadReply.Failed("Invalid file.")
        val url = HttpUrl.Builder().scheme("https").host(endpoint.host).port(target.port)
            .addPathSegments("phone/v1/files").build()
        val mediaType = "application/octet-stream".toMediaType()
        val body = object : RequestBody() {
            override fun contentType() = mediaType
            override fun contentLength(): Long = bytes.size.toLong()
            override fun writeTo(sink: BufferedSink) {
                val total = bytes.size
                var offset = 0
                var lastReported = -1f
                while (offset < total) {
                    val count = minOf(16 * 1024, total - offset)
                    sink.write(bytes, offset, count)
                    offset += count
                    val ratio = offset.toFloat() / total.toFloat()
                    if (ratio >= 1f || ratio - lastReported >= 0.05f) {
                        lastReported = ratio
                        onProgress(ratio)
                    }
                }
            }
        }
        val request = Request.Builder().url(url).header("Authorization", "Bearer $token")
            .header("X-ASB-File-Name", encodedName).post(body).build()
        val clientForUpload = if (target.id.isEmpty()) fileUpload
            else target.client.newBuilder().readTimeout(100, TimeUnit.SECONDS).writeTimeout(65, TimeUnit.SECONDS).build()
        val reply = try {
            call(clientForUpload, request)
        } catch (_: IOException) {
            return@withContext UploadReply.Failed()
        }
        if (reply.code !in 200..299) {
            val error = try { AsbJson.decodeFromString<ErrorReply>(reply.body) } catch (_: SerializationException) { ErrorReply() }
            return@withContext UploadReply.Failed((error.error.ifBlank { error.detail }).replace(token, "[removed]"))
        }
        val parsed = try { AsbJson.parseToJsonElement(reply.body) } catch (_: SerializationException) { null } as? JsonObject
            ?: return@withContext UploadReply.Failed()
        val fileId = (parsed["fileId"] as? JsonPrimitive)?.takeIf { it.isString }?.content.orEmpty()
        val name = (parsed["name"] as? JsonPrimitive)?.takeIf { it.isString }?.content.orEmpty()
        val size = (parsed["size"] as? JsonPrimitive)?.takeIf { !it.isString }?.longOrNull ?: -1L
        if (!fileId.matches(Regex("[0-9a-f]{32}")) || name.isEmpty() || size < 0) return@withContext UploadReply.Failed()
        UploadReply.Uploaded(fileId, name, size)
    }

    /**
     * Sends [text] (and optional uploaded [files] IDs) as a message into the open session [id] on [engine], keyed by [messageId].
     * A 400, 404, 409, 413, and 429 keep the server text, except the 409 in-flight text that means the send may land: that is
     * Failed, as any 5xx and every network error is. The text goes only in the request body, never to a log or a file.
     */
    suspend fun sendMessage(id: String, messageId: String, text: String, engine: String,
                            files: List<String> = emptyList()): MessageReply {
        if (id.isEmpty() || id == "." || id == "..") return MessageReply.Refused("Invalid session ID.")
        val body = buildJsonObject {
            put("messageId", messageId)
            put("text", text)
            if (files.isNotEmpty()) putJsonArray("files") { files.forEach { add(it) } }
        }
        return try {
            request("threads", id, "message", body = body.toString(), only = engine, keepThrottled = true)
            MessageReply.Sent
        } catch (cause: AsbError.Server) {
            val text = cause.message.orEmpty()
            when (cause.code) {
                400, 404, 413, 429 -> MessageReply.Refused(text)
                409 -> if (text == MESSAGE_IN_FLIGHT) MessageReply.Failed(text) else MessageReply.Refused(text)
                // Every 5xx (503 included): the send may have reached the session, so it is Failed, never Refused. Only a
                // server `error` text travels; the generic line for a reply with none becomes the app's own Failed line.
                else -> MessageReply.Failed(text.takeUnless { it == "ASB returned HTTP ${cause.code}. Try again." }.orEmpty())
            }
        } catch (_: AsbError) {
            MessageReply.Failed()
        }
    }

    /** One engine to try: "" is the paired PC; another engine has its own addresses, port, and pin. */
    private class Target(val id: String, val endpoints: List<Endpoint>, val port: Int, val client: OkHttpClient)

    private fun pairedTarget(): Target {
        val endpoints = paths.endpoints
        val first = paths.current?.takeIf { it in endpoints } ?: endpoints.firstOrNull()
        return Target("", first?.let { listOf(it) + (endpoints - it) }.orEmpty(), port, client)
    }

    private fun engineTarget(engine: Engine): Target {
        val saved = engines.endpoint?.takeIf { engines.current == engine.machineId } ?: lastAddresses[engine.machineId]
        val first = saved?.takeIf { it in engine.addresses }
        val endpoints = first?.let { listOf(it) + (engine.addresses - it) } ?: engine.addresses
        return Target(engine.machineId, endpoints, engine.port, pinnedClient(engine.fingerprint))
    }

    private fun target(id: String): Target? =
        if (id.isEmpty()) pairedTarget() else engines.list.firstOrNull { it.machineId == id }?.let(::engineTarget)

    private fun getOrder(): List<Target> {
        val list = engines.list
        val current = engines.current.takeIf { id -> list.any { it.machineId == id } }.orEmpty()
        val others = list.filter { it.machineId != current }.map(::engineTarget)
        if (current.isEmpty()) return listOf(pairedTarget()) + others
        return listOfNotNull(target(current)) + pairedTarget() + others
    }

    /**
     * Once a minute, in the background, so the list never waits for it: a phone on another engine asks its paired PC, and a phone
     * on another path asks the home network address of its PC. The one that answers is the saved one for the next request.
     */
    private fun checkPreferred() {
        val before = place()
        val id = engines.current
        val current = endpoint
        val asked = buildList {
            if (id.isNotEmpty()) add(pairedTarget().let { it to it.endpoints })
            target(id)?.let { target ->
                if (current?.kind != "lan") add(target to target.endpoints.filter { it.kind == "lan" })
            }
        }.filter { (_, endpoints) -> endpoints.isNotEmpty() }
        if (asked.isEmpty()) return
        val now = clock()
        if (checkedAtMs?.let { now - it < 60_000 } == true) return
        checkedAtMs = now
        checks.launch {
            for ((target, endpoints) in asked) {
                val (endpoint, reply) = race(target.client, endpoints, ConcurrentHashMap()) { endpoint ->
                    Request.Builder().url(url(endpoint, target.port, "hello")).header("Authorization", "Bearer $token").build()
                } ?: continue
                // A paired PC that removed this phone also counts: the next read then ends the pairing.
                if (validHello(reply.body) == null && !(reply.code == 401 && target.id.isEmpty())) continue
                // A network change or another read that chose a new place in the meantime wins.
                if (place() == before) usePlace(target, endpoint)
                return@launch
            }
        }
    }

    /** The saved engine and addresses; a slow request compares them, so it does not undo a newer choice. */
    private fun place() = Triple(engines.current, paths.current, engines.endpoint)

    private fun usePlace(target: Target, endpoint: Endpoint) {
        useEngine(target.id, endpoint.takeIf { target.id.isNotEmpty() })
        useAddress(target, endpoint)
    }

    /** Saves the address that answered for its engine; the current engine stays. */
    private fun useAddress(target: Target, endpoint: Endpoint) {
        if (target.id.isEmpty()) {
            if (endpoint != paths.current) paths.current = endpoint
        } else {
            lastAddresses[target.id] = endpoint
            if (engines.current == target.id) useEngine(target.id, endpoint)
        }
    }

    private fun url(endpoint: Endpoint, port: Int, vararg segments: String): HttpUrl =
        HttpUrl.Builder().scheme("https").host(endpoint.host).port(port).addPathSegments("phone/v1")
            .apply { segments.forEach { addPathSegment(it) } }.build()

    private fun useEngine(id: String, endpoint: Endpoint?) {
        if (engines.current != id) engines.current = id
        if (engines.endpoint != endpoint) engines.endpoint = endpoint
    }

    private suspend fun request(
        vararg segments: String,
        body: String? = null,
        authenticated: Boolean = true,
        etag: String? = null,
        etagEngine: String = "",
        etagPath: String? = null,
        force: Boolean = false,
        allowNotModified: Boolean = false,
        secret: String = "",
        only: String? = null,
        probe: Boolean = false,
        query: Map<String, String> = emptyMap(),
        notFound: String? = null,
        keepThrottled: Boolean = false,
        singleAttempt: Boolean = false,
    ): Reply = withContext(Dispatchers.IO) {
        // A POST names its engine, because remote row IDs differ per engine.
        val targets = if (only != null || body != null) listOfNotNull(target(only.orEmpty())) else getOrder()
        val before = place()
        var tried = 0
        var hints = emptyList<Endpoint>()
        var pinMismatches = 0
        var response: Reply? = null
        for (target in targets) {
            // The away-from-home hint names every overlay of a tried engine, also when a POST tried only one endpoint.
            hints = hints + target.endpoints
            val build = { endpoint: Endpoint ->
                val url = url(endpoint, target.port, *segments).newBuilder().apply {
                    if (force) addQueryParameter("force", "1")
                    query.forEach { (name, value) -> addQueryParameter(name, value) }
                }.build()
                Request.Builder().url(url).apply {
                    if (authenticated) header("Authorization", "Bearer $token")
                    if (etag != null && target.id == etagEngine && (etagPath == null || url.encodedPath == etagPath)) {
                        header("If-None-Match", etag)
                    }
                    if (body != null) post(body.toRequestBody("application/json; charset=utf-8".toMediaType()))
                }.build()
            }
            val failures = ConcurrentHashMap<Endpoint, IOException>()
            val answer = if (body == null && !singleAttempt) race(target.client, target.endpoints, failures, build)
                // Pairing sends no token, and the PC accepts a code one time only (a second use gets 403), so it can try the next endpoint.
                else inOrder(target.client, if (authenticated) target.endpoints.take(1) else target.endpoints, failures, build)
            // A pin mismatch can be another device at the same private address on this network.
            tried += failures.size + if (answer == null) 0 else 1
            pinMismatches += failures.values.count(::pinMismatch)
            val (endpoint, reply) = answer ?: continue
            // Another engine that does not know the phone yet (or left the group) is not an answer.
            if (reply.code == 401 && target.id.isNotEmpty()) continue
            if (!probe && place() == before) {
                if (only == null && body == null) usePlace(target, endpoint) else useAddress(target, endpoint)
            }
            response = reply.copy(engine = target.id)
            break
        }
        if (only == null && body == null && response != null) checkPreferred()
        if (response == null) {
            if (tried > 0 && pinMismatches == tried) throw AsbError.PinMismatch
            throw AsbError.Offline(hints.filter { it.kind != "lan" }.map { endpointLabel(it.kind) }.distinct())
        }
        when {
            response.code == 401 -> {
                if (authenticated && !probe) onNotPaired()
                throw AsbError.NotPaired
            }
            // A next-step reply keeps its 429 text for the caller.
            response.code == 429 && !keepThrottled -> throw AsbError.Throttled
            response.code == 404 && notFound != null -> throw AsbError.Server(notFound)
            response.code in 200..299 || (allowNotModified && response.code == 304) -> response
            else -> {
                val error = try { AsbJson.decodeFromString<ErrorReply>(response.body) }
                    catch (_: SerializationException) { ErrorReply() }
                var message = listOf(error.error, error.detail).filter { it.isNotBlank() }.joinToString(" ")
                    .ifEmpty { "ASB returned HTTP ${response.code}. Try again." }
                for (value in listOf(token, secret).filter { it.isNotEmpty() }) message = message.replace(value, "[removed]")
                throw AsbError.Server(message, response.code)
            }
        }
    }

    /** Tries [endpoints] one after the other, each at most once; null when none answers. */
    private suspend fun inOrder(client: OkHttpClient, endpoints: List<Endpoint>, failures: MutableMap<Endpoint, IOException>,
                                build: (Endpoint) -> Request): Pair<Endpoint, Reply>? {
        for (endpoint in endpoints) {
            try { return endpoint to call(client, build(endpoint)) } catch (cause: IOException) { failures[endpoint] = cause }
        }
        return null
    }

    /**
     * Sends one GET to the first of [endpoints] that connects; null when none answers. The first address starts at once and each
     * next one [nextAddressMs] later, so a dead home address costs no 3 s. Only the connection races: a slow reply (a forced scan,
     * a held read) starts no second request, and an address that connects too late sends nothing.
     */
    private suspend fun race(client: OkHttpClient, endpoints: List<Endpoint>, failures: MutableMap<Endpoint, IOException>,
                             build: (Endpoint) -> Request): Pair<Endpoint, Reply>? {
        while (true) {
            val left = endpoints.filter { it !in failures }
            if (left.isEmpty()) return null
            val answer = coroutineScope {
                val winner = AtomicReference<Endpoint>()
                val connected = CompletableDeferred<Unit>()
                val attempts = LinkedHashMap<Endpoint, Deferred<Reply?>>()
                for (endpoint in left) {
                    val attempt = async {
                        try {
                            send(client, build(endpoint)) {
                                (winner.compareAndSet(null, endpoint) || winner.get() == endpoint).also { if (it) connected.complete(Unit) }
                            }
                        } catch (cause: IOException) {
                            if (winner.get().let { it == null || it == endpoint }) failures[endpoint] = cause
                            null
                        }
                    }
                    attempts[endpoint] = attempt
                    withTimeoutOrNull(nextAddressMs) { select { connected.onAwait {}; attempt.onJoin {} } }
                    if (connected.isCompleted) break
                }
                val all = launch { attempts.values.joinAll() }
                select { connected.onAwait {}; all.onJoin {} }
                val first = winner.get() ?: return@coroutineScope null
                attempts.forEach { (endpoint, attempt) -> if (endpoint != first) attempt.cancel() }
                attempts.getValue(first).await()?.let { first to it }
            }
            if (answer != null) return answer
        }
    }

    // A restart of the gateway listener closes its sockets, and the pool hands each closed socket to one request, which fails
    // (retryOnConnectionFailure is off, so a POST never repeats). So a GET that fails on a reused socket drops the idle
    // sockets and tries once on a new one; a GET on a new socket does not retry. [mayUse] sees the connection before the request
    // goes out; false ends the call there.
    private suspend fun send(client: OkHttpClient, request: Request, mayUse: () -> Boolean): Reply {
        val final = AtomicBoolean(false)
        val watched = client.newBuilder().eventListener(object : EventListener() {
            override fun connectStart(call: Call, inetSocketAddress: InetSocketAddress, proxy: Proxy) = final.set(true)
            override fun connectionAcquired(call: Call, connection: Connection) {
                if (mayUse()) return
                final.set(true)
                call.cancel()
            }
        }).build()
        return try {
            call(watched, request)
        } catch (cause: IOException) {
            if (final.get()) throw cause
            client.connectionPool.evictAll()
            call(watched, request)
        }
    }

    private suspend fun call(client: OkHttpClient, request: Request): Reply = suspendCancellableCoroutine { continuation ->
        val call = client.newCall(request)
        continuation.invokeOnCancellation { call.cancel() }
        call.enqueue(object : Callback {
            override fun onFailure(call: Call, cause: IOException) {
                continuation.resumeWithException(cause)
            }

            override fun onResponse(call: Call, response: Response) {
                try {
                    val reply = response.use { Reply(it.code, it.body?.string().orEmpty(), it.header("ETag")) }
                    continuation.resume(reply)
                } catch (cause: IOException) {
                    continuation.resumeWithException(cause)
                }
            }
        })
    }

    private fun pinMismatch(cause: Throwable): Boolean =
        generateSequence(cause) { it.cause }.any { it is SSLPeerUnverifiedException || it is CertificateException }
}
