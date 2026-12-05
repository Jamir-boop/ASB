package local.asb.companion.ui

import java.security.SecureRandom
import java.util.Locale
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.input.TextFieldValue
import kotlin.math.roundToInt
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import local.asb.companion.data.contrastFloor
import local.asb.companion.net.MessageReply
import kotlinx.coroutines.delay

/** The engine limit of a message from the phone, in code points. */
const val MESSAGE_LIMIT = 4_000
internal const val DRAFT_LIMIT = 20_000

/** The draft code-point count at which the composer starts showing the remaining-space counter. */
internal const val MESSAGE_COUNT_SHOW = 3_600

/** Spoken once when the draft reaches [MESSAGE_LIMIT] code points. */
internal const val DRAFT_LIMIT_ANNOUNCEMENT = "4,000 character limit reached"

/** Spoken once when voice recording begins. */
internal const val VOICE_RECORDING_STARTED = "Recording started."

/** Hint above the recording controls explaining what Stop and Back do. */
internal const val VOICE_STOP_HINT = "Stop or Back adds the text to your draft."

internal const val DRAFT_CUT_NOTICE = "Text was cut to 20,000 characters."
internal const val DRAFT_OVER_LIMIT_NOTICE = "Shorten to 4,000 characters to send."

/** The red dot of a recording. */
internal val VOICE_RED = Color(0xffe5484d)

/** The highest `MediaRecorder.getMaxAmplitude` value. */
internal const val VOICE_LEVEL_MAX = 32_767

/** The size of the recording dot at mic [level]: 10 dp when silent, up to 16 dp at [VOICE_LEVEL_MAX]. */
internal fun voiceDotSize(level: Int): Dp = 10.dp + 6.dp * (level.coerceIn(0, VOICE_LEVEL_MAX) / VOICE_LEVEL_MAX.toFloat())

const val MESSAGE_SENT = "Sent."
const val MESSAGE_SENT_WORKING = "Sent. The session reads it while it works."
const val MESSAGE_SENT_AT_PROMPT = "Sent. The session gets it when it is at its prompt."
const val MESSAGE_FAILED = "Delivery not confirmed. Retry will not send a duplicate."
const val MESSAGE_REFUSED_NOT_LIVE = "Not sent. Open the session on the PC, then tap Send again."
const val MESSAGE_SENDING = "Sending"

/** The line of a row that cannot get a message now, by its code; `unsupported` has none, and a missing field has no composer. */
fun messageReasonLine(reason: String): String? = when (reason) {
    "not-live" -> "Open the session on the PC to send a message."
    "relay" -> "The ASB message relay is not running on the PC."
    else -> null
}

private val messageRandom = SecureRandom()

/** A new 32 lowercase hex message ID, as the engine takes it. */
internal fun newMessageId(random: SecureRandom = messageRandom): String =
    ByteArray(16).also(random::nextBytes).joinToString("") { "%02x".format(it) }

/** [text] cut to [limit] code points, as the engine counts; a cut never splits a surrogate pair. */
internal fun takeCodePoints(text: String, limit: Int): String =
    if (text.codePointCount(0, text.length) <= limit) text else text.substring(0, text.offsetByCodePoints(0, limit))

/** Counter line under the composer field once [draft] reaches [MESSAGE_COUNT_SHOW] code points, else null; digits grouped as in the notices. */
internal fun draftCountText(draft: String): String? {
    val count = draft.codePointCount(0, draft.length)
    return when {
        count == MESSAGE_LIMIT -> String.format(Locale.US, "%,d / %,d · Limit reached", count, MESSAGE_LIMIT)
        count >= MESSAGE_COUNT_SHOW -> String.format(Locale.US, "%,d / %,d", count, MESSAGE_LIMIT)
        else -> null
    }
}

/** True when [draft] has more code points than the engine accepts. */
internal fun draftOverLimit(draft: String): Boolean = draft.codePointCount(0, draft.length) > MESSAGE_LIMIT

internal data class DisabledButtonColors(val container: Color, val content: Color)

/** Neutral disabled fill for the Send/Retry button with at least 4.5:1 text contrast on it. */
internal fun disabledSendButtonColors(colors: ActivityColors): DisabledButtonColors {
    val container = colors.track
    val content = hexColor(contrastFloor(colors.muted.hex(), colors.text.hex(), container.hex(), 4.5))
    return DisabledButtonColors(container = container, content = content)
}

/** The static attachment limits line shown at the top of the Attach menu. */
internal fun attachLimitsLine(): String =
    "Up to $MAX_ATTACHMENT_COUNT files, ${MAX_ATTACHMENT_BYTES / (1024L * 1024L)} MiB each"

/** Spoken recording state in exact whole seconds, read on focus without live-region spam. */
internal fun recordingSpeech(elapsedMs: Long): String {
    val totalSeconds = elapsedMs.coerceAtLeast(0L) / 1_000L
    val minutes = totalSeconds / 60L
    val seconds = totalSeconds % 60L
    val minWord = if (minutes == 1L) "minute" else "minutes"
    val secWord = if (seconds == 1L) "second" else "seconds"
    return "Recording, $minutes $minWord $seconds $secWord"
}

enum class ComposerStatus { Ready, Sending, Sent, Failed, Refused }

/**
 * The composer of the chat screen: the draft, the message ID of this draft, and its state. The draft and every text stay in
 * screen state only: never saved, logged, or in a notification. The engine keys a send by (row, messageId), so any new draft
 * after a send attempt gets a new ID.
 */
data class Composer(
    val draft: String = "",
    val messageId: String = newMessageId(),
    val status: ComposerStatus = ComposerStatus.Ready,
    val serverText: String = "",
    val attachments: List<PickedAttachment> = emptyList(),
    val attachNote: String = "",
    val draftCut: Boolean = false,
) {
    val locked: Boolean get() = status == ComposerStatus.Sending

    fun type(text: String): Composer {
        if (locked) return this
        val value = takeCodePoints(text, DRAFT_LIMIT)
        val cut = value != text
        if (value == draft) return if (cut == draftCut) this else copy(draftCut = cut)
        // After an attempt the text is a new draft: a new ID, so the PC never answers it with the old attempt's stored reply.
        return copy(draft = value, draftCut = cut, status = ComposerStatus.Ready, serverText = "", attachNote = "",
            messageId = if (status == ComposerStatus.Ready) messageId else newMessageId())
    }

    /** Adds valid picked files up to [MAX_ATTACHMENT_COUNT]; invalid type, empty, >10 MiB, or overflow shows a note and skips. */
    fun addAttachments(items: List<PickedAttachment>): Composer {
        if (locked || items.isEmpty()) return this
        val next = attachments.toMutableList()
        var note = ""
        for (item in items) {
            when {
                !isAllowedAttachment(item.name) -> note = ATTACH_BAD_TYPE_LINE
                item.size == 0L -> note = ATTACH_EMPTY_LINE
                item.size > MAX_ATTACHMENT_BYTES -> note = ATTACH_TOO_LARGE_LINE
                next.size >= MAX_ATTACHMENT_COUNT -> note = ATTACH_LIMIT_LINE
                else -> next += item
            }
        }
        return if (next.size != attachments.size) {
            copy(attachments = next, attachNote = note, status = ComposerStatus.Ready, serverText = "",
                messageId = if (status == ComposerStatus.Ready) messageId else newMessageId())
        } else if (note.isNotEmpty()) {
            copy(attachNote = note)
        } else {
            this
        }
    }

    fun removeAttachment(key: String): Composer {
        if (locked) return this
        val next = attachments.filterNot { it.key == key }
        if (next.size == attachments.size) return this
        return copy(attachments = next, attachNote = "", status = ComposerStatus.Ready, serverText = "",
            messageId = if (status == ComposerStatus.Ready) messageId else newMessageId())
    }

    fun attachmentProgress(key: String, progress: Float?): Composer =
        if (!locked) this else copy(attachments = attachments.map {
            if (it.key == key && it.uploadedId == null) it.copy(progress = progress) else it
        })

    fun attachmentUploaded(key: String, fileId: String, uploadedAtMs: Long): Composer =
        copy(attachments = attachments.map {
            if (it.key == key) it.copy(uploadedId = fileId, uploadedAtMs = uploadedAtMs, progress = null) else it
        })

    /** Keeps the draft, chips, and any already-uploaded IDs after an upload failure so the user can retry Send. */
    fun uploadFailed(message: String): Composer = copy(
        status = ComposerStatus.Refused,
        serverText = message.ifBlank { ATTACH_UPLOAD_FAILED },
        attachNote = "",
        attachments = attachments.map { it.copy(progress = null) },
    )

    fun sending(): Composer = copy(status = ComposerStatus.Sending, serverText = "", attachNote = "")

    /** [reply] is null after a network error. Sent clears the field and chips and makes the next draft's ID new. */
    fun replied(reply: MessageReply?): Composer = when (reply) {
        MessageReply.Sent -> Composer(messageId = newMessageId(), status = ComposerStatus.Sent)
        is MessageReply.Refused -> copy(
            status = ComposerStatus.Refused,
            serverText = reply.message,
            attachments = if (reply.message == ATTACH_MISSING_ERROR) {
                attachments.map { it.copy(uploadedId = null, uploadedAtMs = 0L, progress = null) }
            } else {
                attachments.map { it.copy(progress = null) }
            },
        )
        is MessageReply.Failed -> copy(status = ComposerStatus.Failed, serverText = reply.message,
            attachments = attachments.map { it.copy(progress = null) })
        null -> copy(status = ComposerStatus.Failed, attachments = attachments.map { it.copy(progress = null) })
    }

    fun canSend(): Boolean = !locked && !draftOverLimit(draft) && (draft.isNotBlank() || attachments.isNotEmpty())

    /** A voice transcript goes into the draft, after a space when it has text, and within [DRAFT_LIMIT]. It never sends. */
    fun append(text: String): Composer = type(if (draft.isEmpty()) text else "$draft $text")

    /** True only when the server refused the send because the session is not open on the PC. */
    fun isNotLiveRefusal(): Boolean = status == ComposerStatus.Refused && serverText == "Open the session on the PC to send a message."

    /** The state line under the field; [working] adds the wait note to Sent, [atPrompt] the send-only row's line. */
    fun note(working: Boolean, atPrompt: Boolean = false): String? = when (status) {
        ComposerStatus.Ready -> null
        ComposerStatus.Sending -> MESSAGE_SENDING
        ComposerStatus.Sent -> if (atPrompt) MESSAGE_SENT_AT_PROMPT else if (working) MESSAGE_SENT_WORKING else MESSAGE_SENT
        // A failure that may have reached the session shows the server text when it has one.
        ComposerStatus.Failed -> serverText.ifBlank { MESSAGE_FAILED }
        ComposerStatus.Refused -> if (isNotLiveRefusal()) MESSAGE_REFUSED_NOT_LIVE else serverText
    }

    fun noteIsError(): Boolean = status == ComposerStatus.Failed || status == ComposerStatus.Refused
}

/** After Sent the chat reads at once, and once more after 2 s. */
internal suspend fun refreshAfterSend(refresh: () -> Unit) {
    refresh()
    delay(2_000)
    refresh()
}

/**
 * The composer at the bottom of the chat: the mention list above the multi-line field, the counter and status lines, and
 * the action row. [field] is the field's value with its cursor, which the mention list reads; [onPick] inserts a mention of
 * one item, and [onDismissMention] closes the list. [mic] shows the mic button (hello `transcribe` and row `canMessage`);
 * [voice] is its state, [voiceElapsedMs] its recorded time, and [voiceLevel] the mic input level (0 to [VOICE_LEVEL_MAX]).
 */
@Composable
internal fun MessageComposer(composer: Composer, working: Boolean, field: TextFieldValue, mention: Mention,
    onField: (TextFieldValue) -> Unit, onPick: (MentionItem) -> Unit, onSend: () -> Unit, atPrompt: Boolean = false,
    mic: Boolean = false, voice: VoiceState = VoiceState(), voiceElapsedMs: Long = 0L, voiceLevel: Int = 0,
    onMic: () -> Unit = {}, onVoiceStop: () -> Unit = {}, onVoiceCancel: () -> Unit = {},
    attach: Boolean = false, onAttach: (AttachmentKind) -> Unit = {}, onRemoveAttachment: (String) -> Unit = {},
    onDismissMention: () -> Unit = {}, showRefusalOpen: Boolean = false, openingOnPc: Boolean = false,
    openOnPcNote: String = "", onOpenOnPc: () -> Unit = {}, cannotReachPc: Boolean = false) {
    val colors = activityColors()
    val disabledSend = remember(colors) { disabledSendButtonColors(colors) }
    var attachMenu by remember { mutableStateOf(false) }
    val refusalOpen = showRefusalOpen && composer.isNotLiveRefusal()
    val recording = voice.phase == VoicePhase.Recording
    val overLimit = draftOverLimit(composer.draft)
    val atLimit = !overLimit && composer.draft.codePointCount(0, composer.draft.length) == MESSAGE_LIMIT
    Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp)) {
        if (mention.shown) MentionList(mention, colors, onPick, onDismissMention)
        OutlinedTextField(
            value = field,
            onValueChange = onField,
            enabled = !composer.locked,
            maxLines = 6,
            label = { Text("Message") },
            placeholder = { Text("Type @ to mention a session") },
            textStyle = MaterialTheme.typography.bodyMedium,
            colors = OutlinedTextFieldDefaults.colors(
                unfocusedBorderColor = colors.edge,
                disabledTextColor = colors.text,
                disabledBorderColor = colors.edge,
                disabledLabelColor = colors.muted,
            ),
            modifier = Modifier.fillMaxWidth().heightIn(min = 56.dp),
        )
        if (composer.draftCut) {
            Text(DRAFT_CUT_NOTICE, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp, color = colors.error,
                modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
        }
        draftCountText(composer.draft)?.let { count ->
            Text(count, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp,
                color = if (overLimit || atLimit) colors.error else colors.muted, textAlign = TextAlign.End,
                modifier = Modifier.fillMaxWidth())
        }
        if (overLimit) {
            Text(DRAFT_OVER_LIMIT_NOTICE, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp, color = colors.error,
                modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
        } else if (atLimit) {
            Box(Modifier.semantics {
                liveRegion = LiveRegionMode.Polite
                contentDescription = DRAFT_LIMIT_ANNOUNCEMENT
            })
        }
        if (composer.attachments.isNotEmpty()) {
            DraftAttachmentChips(composer.attachments, composer.locked, colors, onRemoveAttachment)
        }
        if (composer.attachNote.isNotEmpty()) Text(composer.attachNote, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp,
            color = colors.muted, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
        if (mention.note.isNotEmpty()) Text(mention.note, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp,
            color = colors.muted, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
        if (voice.phase == VoicePhase.Transcribing) Text(VOICE_TRANSCRIBING_LINE, fontSize = 12.sp, lineHeight = 18.sp,
            letterSpacing = 0.sp, color = colors.muted, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
        if (voice.phase == VoicePhase.Note) Text(voice.note, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp,
            color = colors.muted, modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
        composer.note(working, atPrompt)?.let { note ->
            if (composer.noteIsError()) {
                Text(note, fontSize = 13.sp, lineHeight = 20.sp, color = colors.error,
                    modifier = Modifier.fillMaxWidth().semantics { liveRegion = LiveRegionMode.Polite })
            } else {
                Text(note, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp, color = colors.muted,
                    modifier = Modifier.fillMaxWidth().semantics { liveRegion = LiveRegionMode.Polite })
            }
        }
        if (composer.status == ComposerStatus.Sending) {
            LinearProgressIndicator(
                modifier = Modifier.fillMaxWidth().height(2.dp),
                color = colors.accent,
                trackColor = colors.track,
            )
        }
        if (refusalOpen) {
            Button(
                onClick = onOpenOnPc,
                enabled = !openingOnPc && !composer.locked,
                shape = RoundedCornerShape(8.dp),
                colors = ButtonDefaults.buttonColors(containerColor = colors.accent, contentColor = colors.background),
                modifier = Modifier.heightIn(min = 48.dp),
            ) {
                Text(if (openingOnPc) OPENING else OPEN_ON_PC, fontSize = 13.sp, fontWeight = FontWeight.Bold)
            }
        }
        if (openOnPcNote.isNotEmpty()) {
            Text(openOnPcNote, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp, color = colors.muted,
                modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
        }
        if (cannotReachPc) Text(CHAT_CANNOT_REACH_PC, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp,
            color = colors.muted)
        if (recording) {
            Box(Modifier.semantics {
                liveRegion = LiveRegionMode.Polite
                contentDescription = VOICE_RECORDING_STARTED
            })
            Text(VOICE_STOP_HINT, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp, color = colors.muted)
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically) {
                // Discard sits at the start, away from where Mic was, so a second tap there cannot drop the recording.
                TextButton(onClick = onVoiceCancel, modifier = Modifier.heightIn(min = 48.dp)
                    .semantics { contentDescription = "Discard recording" }) { Text("Discard") }
                Row(
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    modifier = Modifier.semantics(mergeDescendants = true) {
                        contentDescription = recordingSpeech(voiceElapsedMs)
                    },
                ) {
                    // The dot grows with the mic level inside a fixed box, so the row never moves.
                    val dot by animateDpAsState(voiceDotSize(voiceLevel), label = "voiceLevel")
                    Box(Modifier.size(16.dp), contentAlignment = Alignment.Center) {
                        Box(Modifier.size(dot).background(VOICE_RED, CircleShape).testTag("voice-level-dot"))
                    }
                    Text("Recording", fontSize = 12.sp, color = colors.text, fontWeight = FontWeight.Medium)
                    Text(voiceTime(voiceElapsedMs), fontSize = 12.sp, color = colors.text)
                }
                Spacer(Modifier.weight(1f))
                Button(onClick = onVoiceStop, shape = RoundedCornerShape(8.dp),
                    modifier = Modifier.heightIn(min = 48.dp)) { Text("Stop", fontSize = 13.sp, fontWeight = FontWeight.Bold) }
            }
        } else Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically) {
            Spacer(Modifier.weight(1f))
            if (attach) {
                Box {
                    TextButton(onClick = { attachMenu = true },
                        enabled = !composer.locked,
                        colors = ButtonDefaults.textButtonColors(disabledContentColor = colors.muted),
                        modifier = Modifier.heightIn(min = 48.dp).semantics { contentDescription = "Attach file" }) {
                        Text("Attach", fontSize = 13.sp)
                    }
                    DropdownMenu(expanded = attachMenu, onDismissRequest = { attachMenu = false }) {
                        Text(attachLimitsLine(), fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp, color = colors.muted,
                            modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp))
                        DropdownMenuItem(text = { Text("Photo") }, onClick = {
                            attachMenu = false
                            onAttach(AttachmentKind.Photo)
                        })
                        DropdownMenuItem(text = { Text("File") }, onClick = {
                            attachMenu = false
                            onAttach(AttachmentKind.File)
                        })
                    }
                }
            }
            // After a note line (no speech, a failure, a denial) the mic stays, so the user can try again.
            if (mic && (voice.phase == VoicePhase.Idle || voice.phase == VoicePhase.Note)) TextButton(onClick = onMic,
                enabled = !composer.locked,
                colors = ButtonDefaults.textButtonColors(disabledContentColor = colors.muted),
                modifier = Modifier.heightIn(min = 48.dp).semantics { contentDescription = "Voice input" }) {
                Text("Mic", fontSize = 13.sp)
            }
            Button(onClick = onSend, enabled = composer.canSend(), shape = RoundedCornerShape(8.dp),
                colors = if (refusalOpen) ButtonDefaults.outlinedButtonColors(contentColor = colors.accent)
                    else ButtonDefaults.buttonColors(disabledContainerColor = disabledSend.container,
                        disabledContentColor = disabledSend.content),
                border = if (refusalOpen) BorderStroke(1.dp, colors.edge) else null,
                modifier = Modifier.heightIn(min = 48.dp)) {
                Text(if (composer.status == ComposerStatus.Failed) "Retry" else "Send", fontSize = 13.sp,
                    fontWeight = FontWeight.Bold)
            }
        }
    }
}

@Composable
private fun DraftAttachmentChips(items: List<PickedAttachment>, locked: Boolean, colors: ActivityColors,
    onRemove: (String) -> Unit) {
    FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp)) {
        for (item in items) {
            val sizeLabel = if (item.size >= 0L) ", ${fileSizeText(item.size)}" else ""
            val progressLabel = item.progress?.let { " · ${(it.coerceIn(0f, 1f) * 100f).roundToInt()}%" }.orEmpty()
            Column(Modifier.border(1.dp, colors.divider, RoundedCornerShape(6.dp))
                .padding(start = 8.dp, end = 2.dp, top = 2.dp, bottom = 2.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("${item.name}$sizeLabel$progressLabel", fontSize = 11.sp, color = colors.text,
                        maxLines = 1, overflow = TextOverflow.Ellipsis)
                    IconButton(onClick = { onRemove(item.key) }, enabled = !locked,
                        modifier = Modifier.size(32.dp)) {
                        Icon(Icons.Default.Close, contentDescription = "Remove ${item.name}",
                            tint = colors.muted, modifier = Modifier.size(14.dp))
                    }
                }
                item.progress?.let { ratio ->
                    LinearProgressIndicator(progress = { ratio.coerceIn(0f, 1f) },
                        modifier = Modifier.width(120.dp).height(2.dp).padding(bottom = 2.dp))
                }
            }
        }
    }
}
