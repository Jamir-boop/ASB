package local.asb.companion.data

import java.math.BigDecimal
import java.math.RoundingMode
import kotlinx.serialization.KSerializer
import kotlinx.serialization.Serializable
import kotlinx.serialization.SerializationException
import kotlinx.serialization.builtins.ListSerializer
import kotlinx.serialization.builtins.nullable
import kotlinx.serialization.builtins.serializer
import kotlinx.serialization.descriptors.PrimitiveKind
import kotlinx.serialization.descriptors.PrimitiveSerialDescriptor
import kotlinx.serialization.encoding.Decoder
import kotlinx.serialization.encoding.Encoder
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonDecoder
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.JsonTransformingSerializer
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.longOrNull
import kotlinx.serialization.json.put

val AsbJson = Json { ignoreUnknownKeys = true }

private val jsonNumber = Regex("-?(?:0|[1-9][0-9]*)(?:\\.[0-9]+)?(?:[eE][+-]?[0-9]+)?")
private val longRange = BigDecimal(Long.MIN_VALUE)..BigDecimal(Long.MAX_VALUE)

// An ASB time can have a fraction, so floor it to whole milliseconds.
internal fun floorMillis(value: JsonPrimitive): Long? {
    if (value.isString || !jsonNumber.matches(value.content)) return null
    val number = BigDecimal(value.content)
    // Check the range before setScale so a huge exponent cannot expand into a huge integer.
    return if (number in longRange) number.setScale(0, RoundingMode.FLOOR).longValueExact() else null
}

object MillisSerializer : KSerializer<Long> {
    override val descriptor = PrimitiveSerialDescriptor("local.asb.companion.Millis", PrimitiveKind.LONG)

    override fun deserialize(decoder: Decoder): Long {
        if (decoder !is JsonDecoder) return decoder.decodeLong()
        val value = decoder.decodeJsonElement() as? JsonPrimitive
        return value?.let(::floorMillis) ?: throw SerializationException("Invalid milliseconds")
    }

    override fun serialize(encoder: Encoder, value: Long) = encoder.encodeLong(value)
}

/** An optional count: absent, negative, or not a whole number is 0, so a bad value cannot fail the row. */
object CountSerializer : KSerializer<Int> {
    override val descriptor = PrimitiveSerialDescriptor("local.asb.companion.Count", PrimitiveKind.INT)

    override fun deserialize(decoder: Decoder): Int {
        if (decoder !is JsonDecoder) return decoder.decodeInt()
        val value = decoder.decodeJsonElement() as? JsonPrimitive
        return value?.takeUnless { it.isString }?.intOrNull?.coerceAtLeast(0) ?: 0
    }

    override fun serialize(encoder: Encoder, value: Int) = encoder.encodeInt(value)
}

@Serializable
data class ConnectorInbox(val accounts: List<InboxAccount> = emptyList())

@Serializable
data class InboxAccount(
    val label: String = "",
    val app: String = "other",
    val appName: String = "",
    val title: String = label,
    val waiting: Int = 0,
    val oldestAtMs: Long? = null,
    val newestAtMs: Long? = null,
    val from: List<String> = emptyList(),
)

@Serializable
data class Dashboard(
    @Serializable(with = MillisSerializer::class)
    val generatedAtMs: Long = 0,
    val persistentUnread: Boolean = true,
    val providers: List<Provider> = emptyList(),
    val refreshIntervalMs: Long = 5000,
    val threads: List<Thread> = emptyList(),
    @Serializable(with = MessageListSerializer::class)
    val messages: List<Message> = emptyList(),
    // Raw, so a bad palette cannot fail the whole dashboard; Palette.parse reads it.
    val palette: JsonElement? = null,
)

@Serializable
data class Message(
    val from: String = "",
    val to: String = "",
    @Serializable(with = MillisSerializer::class) val atMs: Long = 0,
)

private object MessageListSerializer : JsonTransformingSerializer<List<Message>>(ListSerializer(Message.serializer())) {
    override fun transformDeserialize(element: JsonElement): JsonElement = JsonArray(
        (element as? JsonArray).orEmpty().mapNotNull { entry ->
            val message = entry as? JsonObject ?: return@mapNotNull null
            if ((message["from"] as? JsonPrimitive)?.isString != true ||
                (message["to"] as? JsonPrimitive)?.isString != true) return@mapNotNull null
            val milliseconds = (message["atMs"] as? JsonPrimitive)?.let(::floorMillis) ?: return@mapNotNull null
            JsonObject(message + ("atMs" to JsonPrimitive(milliseconds)))
        }
    )
}

@Serializable
data class UndeliveredMessage(val atMs: Long, val reason: String, val preview: String)

// Immutable for Compose: every field is a val and no list changes after the decode, so a card of an unchanged row is skipped.
@androidx.compose.runtime.Immutable
@Serializable
data class Thread(
    val id: String = "",
    val sourceLabel: String = "",
    val sourceCount: Int = 0,
    val sourceColor: String = "",
    val sourceShowMarker: Boolean = true,
    val provider: String = "",
    val providerLabel: String = "",
    // The model and effort of the session (view only); an older engine sends none.
    val model: String = "",
    val effort: String = "",
    val title: String = "",
    val cwd: String = "",
    val projectName: String = "",
    val archived: Boolean = false,
    @Serializable(with = MillisSerializer::class)
    val updatedAtMs: Long = 0,
    // Running background commands and agents; sent only when 1 or more, never by an older engine.
    @Serializable(with = CountSerializer::class) val backgroundCommands: Int = 0,
    @Serializable(with = CountSerializer::class) val backgroundAgents: Int = 0,
    // Claude Code ultracode mode or Codex effort ultra; sent only when true, never by an older engine.
    val multiAgentModeIsOn: Boolean = false,
    val state: String = "unknown",
    val reason: String = "",
    @Serializable(with = MillisSerializer::class)
    val workingSinceMs: Long = 0,
    // The pending question (at most 300 characters), sent only while the PC switch for message text is on. It stays in memory:
    // the Needs input notification shows it, and no saved value or log line holds it.
    val questionText: String = "",
    // The open Claude Code question that the phone can answer (local rows only, while the text switch is on); memory only, as
    // questionText. An older engine sends none.
    @Serializable(with = QuestionSerializer::class) val question: PhoneQuestion? = null,
    // The open approval request (a tool or a plan) that the phone can allow or deny; memory only, as question.
    @Serializable(with = ApprovalSerializer::class) val approval: PhoneApproval? = null,
    val actionRequired: Boolean = false,
    // An older engine sends none.
    val actionAttention: Boolean? = null,
    val lastOutcome: String = "",
    // A Claude Code process ended during a task (an Unknown row); an older engine sends none.
    val processEnded: Boolean = false,
    @Serializable(with = MillisSerializer::class)
    val failedAtMs: Long = 0,
    @Serializable(with = MillisSerializer::class)
    val completionAtMs: Long = 0,
    @Serializable(with = MillisSerializer::class)
    val limitResetsAtMs: Long = 0,
    val canOpen: Boolean = false,
    val discardResult: Boolean = false,
    val pinIndex: Int = -1,
    val pinned: Boolean = false,
    val manualUnread: Boolean = false,
    val questionAttention: Boolean = false,
    val nativeAttention: Boolean = false,
    val failedAttention: Boolean = false,
    val completionAttention: Boolean = false,
    val drawer: Boolean = false,
    // The start of an active mute, else 0.
    @Serializable(with = MillisSerializer::class) val mutedAtMs: Long = 0,
    // An active mute; an older engine sends none.
    val muted: Boolean = false,
    // The end of a timed mute, else 0 (a mute until you unmute, or no mute).
    @Serializable(with = MillisSerializer::class) val mutedUntilMs: Long = 0,
    @Serializable(with = MillisSerializer::class) val drawerUntilMs: Long = 0,
    // The absolute reference (asb:1/...), or the code of why there is none; an older engine sends neither.
    val reference: String = "",
    // The compact absolute reference (asb:<m>/<h>); an older engine sends none.
    val compactReference: String = "",
    val referenceUnavailable: String = "",
    val unread: Boolean = false,
    // The unread mark comes from a failed or usage-limit stop; an older engine sends none.
    val alert: Boolean = false,
    val pending: Boolean = false,
    val machineId: String = "",
    val machineName: String = "",
    val remote: Boolean = false,
    val surface: String = "app",
    // A local OpenCode row that a live TUI shows now; it still opens, in kitty. An older engine sends none.
    val inTerminal: Boolean = false,
    val globalId: String = "",
    // The composer: sent only while the PC switch Send messages from phones is ready; a false value has a code in
    // [messageReason]. An older engine sends neither field, and the app shows no composer.
    val canMessage: Boolean? = null,
    val messageReason: String = "",
    // Contract F: true only on local rows with canMessage true while the message switch is ready; member rows never.
    val canAttach: Boolean = false,
    // A member row whose machine offers its chat (the home sets it from the member's phoneMessages flag); an older home sends
    // none, and the app shows no Chat button for it.
    val chat: Boolean? = null,
    val undelivered: List<UndeliveredMessage> = emptyList(),
) {
    /** The ID that is the same on every engine of a machine group; older PCs send no globalId. */
    val key: String get() = globalId.ifEmpty { id }
}

@Serializable
data class QuestionOption(val label: String, val description: String = "")

@Serializable
data class QuestionItem(
    val question: String,
    val header: String = "",
    val options: List<QuestionOption>,
    val multiSelect: Boolean = false,
    val allowOther: Boolean = true,
)

/**
 * An open question of a row. [kind] is `next-step` for a Claude Desktop Code turn that ended with a question; other kinds
 * have no kind. For any kind, [live] is false while the PC cannot take the answer now (for example an agy question with no
 * answer form on the PC screen): the card then shows only [unavailable].
 * [appActions] are the steps that the PC offers to do itself, shown as plain lines.
 */
@Serializable
data class PhoneQuestion(
    val requestId: String,
    val questions: List<QuestionItem>,
    val kind: String = "",
    val live: Boolean = true,
    val unavailable: String = "",
    val appActions: List<String> = emptyList(),
)

/** One answer item, in the order of the questions: the chosen labels, exactly as received, and the typed text. */
data class PhoneAnswer(val selected: List<String>, val other: String? = null)

private val requestIdPattern = Regex("[0-9a-f]{32}")

private fun jsonString(value: JsonElement?): String? = (value as? JsonPrimitive)?.takeIf { it.isString }?.content

/** The app action labels of a next-step question, or null when the array breaks a rule; each limit is the engine's. */
private fun parseAppActions(value: JsonElement): List<String>? {
    val list = value as? JsonArray ?: return null
    if (list.size > 8) return null
    val labels = list.map { entry ->
        val text = jsonString(entry)?.trim() ?: return null
        if (text.isEmpty() || text.codePointCount(0, text.length) > 200) return null
        text
    }
    return labels.takeIf { it.distinct().size == it.size }
}

/**
 * The question of a row, or null when it breaks a rule; the card selects by label, so the labels of a question are unique.
 * A bad `kind`, `live`, `unavailable`, or `appActions` value drops only that field, never the card.
 */
internal fun parseQuestion(value: JsonElement): PhoneQuestion? {
    val root = value as? JsonObject ?: return null
    val requestId = jsonString(root["requestId"])?.takeIf { requestIdPattern.matches(it) } ?: return null
    val kind = jsonString(root["kind"]).orEmpty()
    val nextStep = kind == "next-step"
    val list = (root["questions"] as? JsonArray)?.takeIf { it.size in 1..4 } ?: return null
    val questions = list.map { entry ->
        val item = entry as? JsonObject ?: return null
        val text = jsonString(item["question"])?.takeIf { it.isNotEmpty() } ?: return null
        val header = item["header"]?.let { jsonString(it) ?: return null } ?: ""
        val multiSelect = item["multiSelect"]?.let { (it as? JsonPrimitive)?.takeIf { p -> !p.isString }?.booleanOrNull ?: return null } ?: false
        val allowOther = item["allowOther"]?.let { (it as? JsonPrimitive)?.takeIf { p -> !p.isString }?.booleanOrNull ?: return null } ?: true
        // A next-step question may have no reply labels: then only Other answers it.
        val options = (item["options"] as? JsonArray)?.takeIf { if (nextStep) it.size <= 8 else it.size in 1..8 }?.map { option ->
            val fields = option as? JsonObject ?: return null
            val label = jsonString(fields["label"])?.takeIf { it.isNotEmpty() } ?: return null
            QuestionOption(label, fields["description"]?.let { jsonString(it) ?: return null } ?: "")
        } ?: return null
        if (options.distinctBy { it.label }.size != options.size) return null
        QuestionItem(text, header, options, multiSelect, allowOther)
    }
    val live = root["live"]?.let { jsonBoolean(it) } ?: true
    val unavailable = jsonString(root["unavailable"]).orEmpty()
    val appActions = root["appActions"]?.let { parseAppActions(it) } ?: emptyList()
    return PhoneQuestion(requestId, questions, kind, live, unavailable, appActions)
}

/** A malformed question is null, so it cannot fail its row. */
object QuestionSerializer : KSerializer<PhoneQuestion?> {
    override val descriptor = PhoneQuestion.serializer().nullable.descriptor

    override fun deserialize(decoder: Decoder): PhoneQuestion? {
        if (decoder !is JsonDecoder) return decoder.decodeSerializableValue(PhoneQuestion.serializer().nullable)
        return parseQuestion(decoder.decodeJsonElement())
    }

    override fun serialize(encoder: Encoder, value: PhoneQuestion?) =
        encoder.encodeSerializableValue(PhoneQuestion.serializer().nullable, value)
}

@Serializable
data class ApprovalItem(val label: String, val text: String, val mono: Boolean = false)

/**
 * An open approval request; [kind] is `tool` or `plan`, and [note] means that a deny can carry a typed note. [allowLabel] is the app's
 * own name of what Allow does (mcode: `Always allow matching actions`), or null. [allowAlwaysLabel] enables the separate
 * always-allow choice on agents whose protocol supports it.
 */
@Serializable
data class PhoneApproval(
    val requestId: String,
    val kind: String,
    val title: String,
    val display: List<ApprovalItem> = emptyList(),
    val note: Boolean = false,
    val allowLabel: String? = null,
    val allowAlwaysLabel: String? = null,
)

private fun jsonBoolean(value: JsonElement): Boolean? = (value as? JsonPrimitive)?.takeIf { !it.isString }?.booleanOrNull

/** The approval of a row, or null when it breaks a rule. The limits are wider than the engine's, so a larger engine limit needs no update. */
internal fun parseApproval(value: JsonElement): PhoneApproval? {
    val root = value as? JsonObject ?: return null
    val requestId = jsonString(root["requestId"])?.takeIf { requestIdPattern.matches(it) } ?: return null
    val kind = jsonString(root["kind"])?.takeIf { it == "tool" || it == "plan" } ?: return null
    val title = jsonString(root["title"])?.takeIf { it.length in 1..300 } ?: return null
    val display = root["display"]?.let { list ->
        (list as? JsonArray)?.takeIf { it.size <= 8 }?.map { entry ->
            val item = entry as? JsonObject ?: return null
            val label = jsonString(item["label"])?.takeIf { it.length in 1..40 } ?: return null
            val text = jsonString(item["text"])?.takeIf { it.length <= 16_000 } ?: return null
            ApprovalItem(label, text, item["mono"]?.let { jsonBoolean(it) ?: return null } ?: false)
        } ?: return null
    } ?: emptyList()
    if (display.sumOf { it.text.length } > 32_000) return null
    val note = root["note"]?.let { jsonBoolean(it) ?: return null } ?: false
    // A bad label drops the card: the default label could name another action than the PC takes.
    val allowLabel = root["allowLabel"]?.let { label -> jsonString(label)?.takeIf { it.length in 1..64 && it.isNotBlank() } ?: return null }
    val allowAlwaysLabel = root["allowAlwaysLabel"]?.let { label ->
        jsonString(label)?.takeIf { it.length in 1..64 && it.isNotBlank() } ?: return null
    }
    return PhoneApproval(requestId, kind, title, display, note, allowLabel, allowAlwaysLabel)
}

/** A malformed approval is null, so it cannot fail its row. */
object ApprovalSerializer : KSerializer<PhoneApproval?> {
    override val descriptor = PhoneApproval.serializer().nullable.descriptor

    override fun deserialize(decoder: Decoder): PhoneApproval? {
        if (decoder !is JsonDecoder) return decoder.decodeSerializableValue(PhoneApproval.serializer().nullable)
        return parseApproval(decoder.decodeJsonElement())
    }

    override fun serialize(encoder: Encoder, value: PhoneApproval?) =
        encoder.encodeSerializableValue(PhoneApproval.serializer().nullable, value)
}

/** The saved attention bits, and the request IDs for Needs input. */
@Serializable
data class Mark(
    val bits: Int,
    // A saved Needs input mark from an older app has null instead of two IDs (empty when not alerting).
    val approvalRequestId: String? = null,
    val questionRequestId: String? = null,
)

@Serializable
data class Provider(
    val id: String = "",
    val label: String = "",
    val status: String = "",
    val message: String = "",
)

/** An optional JSON boolean: absent or non-boolean is null, so a bad value cannot fail hello. */
private object OptionalBooleanSerializer : KSerializer<Boolean?> {
    override val descriptor = Boolean.serializer().nullable.descriptor

    override fun deserialize(decoder: Decoder): Boolean? =
        if (decoder is JsonDecoder) (decoder.decodeJsonElement() as? JsonPrimitive)?.takeIf { !it.isString }?.booleanOrNull
        else decoder.decodeSerializableValue(Boolean.serializer().nullable)

    override fun serialize(encoder: Encoder, value: Boolean?) =
        encoder.encodeSerializableValue(Boolean.serializer().nullable, value)
}

@Serializable
data class Hello(
    val api: Int = 0,
    val asbVersion: String = "",
    val deviceId: String = "",
    val serverName: String = "",
    /** The addresses the gateway listens on now; empty from a PC before version 2 links. */
    val addresses: List<Endpoint> = emptyList(),
    val engines: List<Engine> = emptyList(),
    /** Whether the PC switch for message text is on; null from an older PC that has no such switch. */
    @Serializable(with = OptionalBooleanSerializer::class)
    val sendText: Boolean? = null,
    /** The chat reply has tool items while the app asks with `tools=1`; an older PC sends none. */
    val chatTools: Boolean = false,
    /** The phone can upload files while the files route is available; an older PC sends none. */
    val files: Boolean = false,
)

/** Another ASB engine of the paired PC's machine group (hello `engines`); the phone token is the same on all. */
@Serializable
data class Engine(
    val machineId: String = "",
    val name: String = "",
    val port: Int = 0,
    val fingerprint: String = "",
    val addresses: List<Endpoint> = emptyList(),
)

@Serializable
data class PairReply(
    val deviceId: String = "",
    val token: String = "",
    val serverName: String = "",
    val api: Int = 0,
)

@Serializable
data class ErrorReply(val error: String = "", val detail: String = "")

/**
 * One turn of the chat view: `user`, `assistant`, or `peer` with the sender [name], or `tool` with the tool [name], its one-line
 * [text] label, and its [state]. [cut] is true when the engine cut the text; the text then ends with `…` already, and the screen
 * shows it as it is. [fromPhone] marks a peer turn that the owner sent from the phone. [more] is positive only on a tool item that
 * stands for the rest of a run. [attachments] are the files of a turn that the owner sent from the phone. The text stays in memory
 * only.
 */
data class ChatTurn(val role: String, val name: String, val text: String, val atMs: Long, val cut: Boolean,
                    val fromPhone: Boolean = false, val state: String = "", val more: Int = 0,
                    val attachments: List<ChatAttachment> = emptyList())

/** One file of a phone turn: its safe name and its size in bytes. The PC path is never in the reply. */
data class ChatAttachment(val name: String, val size: Long)

/** The newest turns of a session's chat, oldest first; [more] means older turns exist that the reply does not hold. */
data class ChatReply(val turns: List<ChatTurn>, val more: Boolean, val older: String? = null)

private val chatRoles = setOf("user", "assistant", "peer")
private val toolStates = setOf("done", "failed", "running", "stopped")

/** A tool item of the turn list, or null when it breaks a rule; the reply keeps its other turns. */
private fun parseToolTurn(turn: JsonObject): ChatTurn? {
    val more = (turn["more"] as? JsonPrimitive)?.takeIf { !it.isString }?.intOrNull
    if (more != null) return ChatTurn("tool", "", "", 0, false, more = more).takeIf { more > 0 }
    val name = jsonString(turn["name"])?.takeIf { it.isNotEmpty() } ?: return null
    val label = jsonString(turn["label"]) ?: return null
    val state = jsonString(turn["state"])?.takeIf { it in toolStates } ?: return null
    val atMs = (turn["atMs"] as? JsonPrimitive)?.let(::floorMillis) ?: return null
    return ChatTurn("tool", name, label, atMs, false, state = state)
}

/** The attachments of a turn (at most 4 kept); an entry that breaks a rule is dropped, not the turn. */
private fun parseAttachments(value: JsonElement?): List<ChatAttachment> =
    (value as? JsonArray).orEmpty().mapNotNull { entry ->
        val item = entry as? JsonObject ?: return@mapNotNull null
        val name = jsonString(item["name"])?.takeIf { it.isNotEmpty() } ?: return@mapNotNull null
        val size = (item["size"] as? JsonPrimitive)?.takeIf { !it.isString }?.longOrNull?.takeIf { it >= 0 }
            ?: return@mapNotNull null
        ChatAttachment(name, size)
    }.take(4)

/** The reply of the chat route; a turn that breaks a rule is dropped, not the reply. */
internal fun parseChat(value: JsonElement): ChatReply? {
    val root = value as? JsonObject ?: return null
    val turns = (root["turns"] as? JsonArray)?.mapNotNull { entry ->
        val turn = entry as? JsonObject ?: return@mapNotNull null
        val role = jsonString(turn["role"]) ?: return@mapNotNull null
        if (role == "tool") return@mapNotNull parseToolTurn(turn)
        if (role !in chatRoles) return@mapNotNull null
        val text = jsonString(turn["text"]) ?: return@mapNotNull null
        val atMs = (turn["atMs"] as? JsonPrimitive)?.let(::floorMillis) ?: return@mapNotNull null
        val cut = (turn["cut"] as? JsonPrimitive)?.takeIf { !it.isString }?.booleanOrNull ?: return@mapNotNull null
        // A peer turn names its sender; a turn from anyone else with no name still shows.
        val name = jsonString(turn["name"]).orEmpty()
        if (role == "peer" && name.isEmpty()) return@mapNotNull null
        val fromPhone = (turn["fromPhone"] as? JsonPrimitive)?.takeIf { !it.isString }?.booleanOrNull ?: false
        ChatTurn(role, name, text, atMs, cut, fromPhone, attachments = parseAttachments(turn["attachments"]))
    } ?: return null
    val more = (root["more"] as? JsonPrimitive)?.takeIf { !it.isString }?.booleanOrNull ?: return null
    val older = jsonString(root["older"])?.takeIf { it.length in 1..128 && it.all { char -> char in ' '..'~' } }
    return ChatReply(turns, more, older)
}

private val hexColor = Regex("#[0-9a-fA-F]{6}")

// Port of luminance.
fun luminance(color: String): Double = listOf(1 to .2126, 3 to .7152, 5 to .0722).sumOf { (start, weight) ->
    val value = color.substring(start, start + 2).toInt(16) / 255.0
    (if (value <= .04045) value / 12.92 else Math.pow((value + .055) / 1.055, 2.4)) * weight
}

// Port of contrast.
fun contrast(first: String, second: String): Double {
    val a = luminance(first)
    val b = luminance(second)
    return (maxOf(a, b) + .05) / (minOf(a, b) + .05)
}

// CIE L* (D65) from the relative luminance that contrast uses.
fun lightness(color: String): Double {
    val y = luminance(color)
    return if (y > 216.0 / 24389) 116 * Math.cbrt(y) - 16 else 24389.0 / 27 * y
}

// Port of mix_color. Math.rint rounds half to even, as the board does.
fun mixColor(background: String, foreground: String, fraction: Double): String = "#" + listOf(1, 3, 5).joinToString("") { start ->
    val value = background.substring(start, start + 2).toInt(16) * (1 - fraction) +
        foreground.substring(start, start + 2).toInt(16) * fraction
    Math.rint(value).toInt().toString(16).padStart(2, '0')
}

// Port of display_source_color: "" when no mix toward white reaches 3:1 on every surface.
fun displaySourceColor(color: String, surfaces: List<String>): String {
    for (percent in 0..100) {
        val displayed = mixColor(color, "#ffffff", percent / 100.0)
        if (surfaces.all { contrast(displayed, it) >= 3 }) return displayed
    }
    return ""
}

// Port of edge_color: the weakest mix of color into base, from fraction up, with 3:1 contrast on each surface.
fun edgeColor(base: String, color: String, fraction: Double, surfaces: List<String>): String {
    for (percent in Math.rint(fraction * 100).toInt()..100) {
        val value = mixColor(base, color, percent / 100.0)
        if (surfaces.all { contrast(value, it) >= 3 }) return value
    }
    return color
}

// Port of contrast_floor: the weakest mix of ink into color with the minimum contrast on the surface.
fun contrastFloor(color: String, ink: String, surface: String, minimum: Double = 4.5): String {
    for (percent in 0..100) {
        val value = mixColor(color, ink, percent / 100.0)
        if (contrast(value, surface) >= minimum) return value
    }
    return ink
}

/**
 * Port of accent_guard: a data color changes only its OKLCH lightness, in 0.005 steps, when it is similar to the accent (both with
 * chroma 0.04 or more, hues less than 30° apart, under 1.5:1; target 2:1 on the accent) or near it (OKLab distance under 0.09 at
 * any chroma and hue; target 0.09 or more). Both targets also need 3:1 on the background. It takes the first passing color away
 * from the accent lightness; the first passing color the other way wins only when its chroma is more than 0.01 higher. With no
 * passing color it stays [color].
 */
fun accentGuard(color: String, accent: String, background: String): String {
    val (lightness, a, b) = oklab(color)
    val accentLab = oklab(accent)
    val (accentLightness, aa, ab) = accentLab
    val chroma = Math.hypot(a, b)
    val hue = degrees360(Math.toDegrees(Math.atan2(b, a)))
    val distance = Math.abs(degrees360(hue - degrees360(Math.toDegrees(Math.atan2(ab, aa))) + 180) - 180)
    val similar = chroma >= .04 && Math.hypot(aa, ab) >= .04 && distance < 30 && contrast(color, accent) < 1.5
    val near = labDistance(oklab(color), accentLab) < .09
    if (!similar && !near) return color
    fun first(sign: Int): String? {
        var step = lightness
        while (step > 0 && step < 1) {
            step = (step + sign * .005).coerceIn(0.0, 1.0)
            val candidate = oklchColor(step, chroma, hue)
            if (contrast(candidate, background) >= 3 && (!similar || contrast(candidate, accent) >= 2) &&
                (!near || labDistance(oklab(candidate), accentLab) >= .09)) return candidate
        }
        return null
    }
    val direction = if (lightness <= accentLightness) -1 else 1
    val away = first(direction)
    val other = first(-direction)
    // The other direction wins only with clearly more chroma after gamut mapping, so an error color does not turn near-white.
    if (away != null && other != null && labChroma(other) > labChroma(away) + .01) return other
    return away ?: other ?: color
}

private fun labDistance(x: Triple<Double, Double, Double>, y: Triple<Double, Double, Double>): Double =
    Math.sqrt((x.first - y.first).let { it * it } + (x.second - y.second).let { it * it } + (x.third - y.third).let { it * it })

private fun labChroma(color: String): Double = oklab(color).let { Math.hypot(it.second, it.third) }

/**
 * Port of status_text_on: a status word color with 4.5:1 on [surface]. Below that, its OKLCH lightness moves away from the
 * surface lightness in 0.005 steps with the same hue and chroma; at 0 or 1 it is [text].
 */
fun statusTextOn(color: String, surface: String, text: String): String {
    if (contrast(color, surface) >= 4.5) return color
    var (value, a, b) = oklab(color)
    val chroma = Math.hypot(a, b)
    val hue = degrees360(Math.toDegrees(Math.atan2(b, a)))
    val step = if (value >= oklab(surface).first) .005 else -.005
    while (value > 0 && value < 1) {
        value = (value + step).coerceIn(0.0, 1.0)
        val candidate = oklchColor(value, chroma, hue)
        if (contrast(candidate, surface) >= 4.5) return candidate
    }
    return text
}

// The angle from 0 to 360, also for a negative value.
private fun degrees360(value: Double): Double = (value % 360 + 360) % 360

// Text keeps 4.5:1: the first mix of color toward text that has it on every surface.
fun readableColor(color: String, text: String, surfaces: List<String>): String {
    for (percent in 0..100) {
        val value = mixColor(color, text, percent / 100.0)
        if (surfaces.all { contrast(value, it) >= 4.5 }) return value
    }
    return text
}

// Port of highlight_color.
fun highlightColor(background: String, accent: String): String = mixColor(background, accent, .15)

// The selected answer option: the first accent mix into the background, in 1 % steps, with 1.7:1 against the background,
// so a selected option is visible in every palette while its text keeps 4.5:1 (PaletteTest checks both). A disabled
// selected option (the answer sends or was sent) uses 1.3:1: dimmer, but still not the unselected background.
fun selectedOptionColor(background: String, accent: String, minimumContrast: Double = 1.7): String {
    for (percent in 0..100) {
        val value = mixColor(background, accent, percent / 100.0)
        if (contrast(value, background) >= minimumContrast) return value
    }
    return accent
}

// Port of quiet_color: the first mix of color into the background, from fraction up, with 4.5:1 on both surfaces.
fun quietColor(background: String, color: String, fraction: Double, highlight: String): Pair<String, Double> {
    for (percent in Math.rint(fraction * 100).toInt()..100) {
        val mixed = mixColor(background, color, percent / 100.0)
        if (contrast(mixed, background) >= 4.5 && contrast(mixed, highlight) >= 4.5) return mixed to percent / 100.0
    }
    return color to 1.0
}

/**
 * The quiet title and caption: when the title is less than 10 L* above the caption, the caption fraction goes down
 * one percent at a time to its 4.5:1 floor, then the title fraction goes up, until the step is 10 or more.
 */
fun quietTones(background: String, text: String, caption: String, captionFraction: Double, highlight: String): Pair<String, String> {
    val (title, titleFraction) = quietColor(background, text, .67, highlight)
    val (quiet, fraction) = quietColor(background, caption, captionFraction, highlight)
    fun step(first: String, second: String) = lightness(first) - lightness(second) >= 10
    if (step(title, quiet)) return title to quiet
    val floor = quietColor(background, caption, 0.0, highlight).second
    var lowered = quiet
    for (percent in Math.rint(fraction * 100).toInt() downTo Math.rint(floor * 100).toInt()) {
        lowered = mixColor(background, caption, percent / 100.0)
        if (step(title, lowered)) return title to lowered
    }
    var raised = title
    for (percent in Math.rint(titleFraction * 100).toInt()..100) {
        raised = mixColor(background, text, percent / 100.0)
        if (step(raised, lowered)) break
    }
    return raised to lowered
}

// Port of limited_color.
fun limitedColor(background: String, text: String): Pair<String, Double> = quietColor(background, text, 0.0, background)

/** The PC window palette (dashboard `palette`), with the values that the desktop derives from it. */
data class Palette(
    val mode: String = "gnome",
    val background: String = "#222226",
    val text: String = "#ffffff",
    val accent: String = "#78aeed",
    val muted: String = mixColor(background, text, .72),
    val divider: String = mixColor(background, text, .3),
    val success: String = "#8ff0a4",
    val warning: String = "#f8e45c",
) {
    val custom: Boolean get() = mode == "custom"
    // As set_palette: Custom mixes the accent in, GNOME uses the foreground at 7%.
    val highlight: String = if (mode == "custom") highlightColor(background, accent) else mixColor(background, text, .07)
    private val quiet: Pair<String, String> =
        if (mode == "custom") quietTones(background, text, muted, .85, highlight) else quietTones(background, text, text, .5, highlight)
    val quietTitle: String = quiet.first
    val quietCaption: String = quiet.second
    val limited: String = limitedColor(background, text).first
    val limitedPressed: String = quietColor(background, text, 0.0, highlight).first

    fun toJson(): String = buildJsonObject {
        put("mode", mode)
        put("colors", buildJsonObject {
            for ((key, value) in listOf("background" to background, "text" to text, "accent" to accent,
                "muted" to muted, "divider" to divider, "success" to success, "warning" to warning)) put(key, value)
        })
    }.toString()

    companion object {
        /** null when the value is not a palette object; a bad mode or color takes the fallback value. */
        fun parse(value: JsonElement?): Palette? {
            val palette = value as? JsonObject ?: return null
            val colors = palette["colors"] as? JsonObject
            fun color(key: String): String? = (colors?.get(key) as? JsonPrimitive)
                ?.takeIf { it.isString && hexColor.matches(it.content) }?.content?.lowercase()
            val fallback = Palette()
            val mode = (palette["mode"] as? JsonPrimitive)?.takeIf { it.isString }?.content
            val background = color("background") ?: fallback.background
            val text = color("text") ?: fallback.text
            return Palette(
                mode = if (mode == "custom") "custom" else "gnome",
                background = background,
                text = text,
                accent = color("accent") ?: fallback.accent,
                muted = color("muted") ?: mixColor(background, text, .72),
                divider = color("divider") ?: mixColor(background, text, .3),
                success = color("success") ?: fallback.success,
                warning = color("warning") ?: fallback.warning,
            )
        }
    }
}
