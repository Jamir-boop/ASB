package local.asb.companion.ui

import java.security.SecureRandom
import java.util.Locale
import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.tween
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
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.LinearWavyProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.text.input.TextFieldValue
import kotlin.math.roundToInt
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import local.asb.companion.data.contrastFloor
import local.asb.companion.net.MessageReply
import kotlinx.coroutines.delay

/** The engine limit of a message from the phone, in code points. */
const val MESSAGE_LIMIT = 12_000
internal const val AGY_MESSAGE_LIMIT = 4_000
internal const val DRAFT_LIMIT = 20_000

internal const val DRAFT_CUT_NOTICE = "Text was cut to 20,000 characters."

const val MESSAGE_SENT = "Sent."
const val MESSAGE_SENT_WORKING = "Sent. The session reads it while it works."
const val MESSAGE_SENT_AT_PROMPT = "Sent. The session gets it when it is at its prompt."
const val MESSAGE_FAILED = "Delivery not confirmed. Retry will not send a duplicate."
internal const val MESSAGE_FAILED_OLD = "Delivery not confirmed. Retry can send it a second time."
const val MESSAGE_REFUSED_NOT_LIVE = "Not sent. Open the session on the PC, then tap Send again."
const val MESSAGE_SENDING = "Sending"

/** The PC knows a message ID for 10 minutes. This is one minute less, for the time on the way. */
internal const val MESSAGE_ID_KNOWN_MS = 9 * 60_000L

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

internal fun phoneMessageLimit(provider: String?): Int = if (provider == "antigravity") AGY_MESSAGE_LIMIT else MESSAGE_LIMIT

/** Show the counter when the draft reaches 90% of the send limit. */
internal fun draftCountText(count: Int, limit: Int): String? =
    when {
        count == limit -> String.format(Locale.US, "%,d / %,d · Limit reached", count, limit)
        count >= limit * 9 / 10 -> String.format(Locale.US, "%,d / %,d", count, limit)
        else -> null
    }

internal fun draftLimitAnnouncement(limit: Int): String = String.format(Locale.US, "%,d character limit reached", limit)

internal fun draftOverLimitNotice(limit: Int): String = String.format(Locale.US, "Shorten to %,d characters to send.", limit)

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

enum class ComposerStatus { Ready, Sending, Sent, Failed, Refused }

/**
 * The composer of the chat screen: the draft, the message ID of this draft, and its state. The draft and every text stay in
 * memory only ([ChatMemory]): never saved, logged, or in a notification. The engine keys a send by (row, messageId), so any new draft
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
    /** The start of the send, which a poll compares with the phone turns: the first attempt that the PC can have, else the newest. */
    val attemptAtMs: Long = 0L,
    /** An attempt with this message ID was not confirmed, so the PC can have the message. A later refusal does not change that. */
    val unconfirmed: Boolean = false,
    /** The PC no longer knows the ID of an [unconfirmed] message, so the note says that Retry can send it a second time. */
    val retryCanRepeat: Boolean = false,
) {
    val locked: Boolean get() = status == ComposerStatus.Sending

    fun type(text: String): Composer {
        if (locked) return this
        val value = takeCodePoints(text, DRAFT_LIMIT)
        val cut = value != text
        if (value == draft) return if (cut == draftCut) this else copy(draftCut = cut)
        return edited().copy(draft = value, draftCut = cut)
    }

    /** After an attempt an edit makes a new draft: a new ID, so the PC never answers it with the old attempt's stored reply. */
    private fun edited(): Composer = copy(status = ComposerStatus.Ready, serverText = "", attachNote = "",
        messageId = if (status == ComposerStatus.Ready) messageId else newMessageId(), unconfirmed = false, retryCanRepeat = false)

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
            edited().copy(attachments = next, attachNote = note)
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
        return edited().copy(attachments = next)
    }

    fun attachmentProgress(key: String, progress: Float?): Composer =
        copy(attachments = attachments.map {
            if (it.key == key && it.uploadedId == null) it.copy(progress = progress) else it
        })

    fun attachmentUploaded(key: String, fileId: String, uploadedAtMs: Long, engine: String = ""): Composer =
        copy(attachments = attachments.map {
            if (it.key == key) it.copy(uploadedId = fileId, uploadedAtMs = uploadedAtMs, uploadedEngine = engine, progress = null) else it
        })

    /** Keeps the draft, chips, and any already-uploaded IDs after an upload failure so the user can retry Send. */
    fun uploadFailed(message: String): Composer = copy(
        status = ComposerStatus.Refused,
        serverText = message.ifBlank { ATTACH_UPLOAD_FAILED },
        attachNote = "",
        attachments = attachments.map { it.copy(progress = null) },
    )

    fun sending(atMs: Long = attemptAtMs): Composer =
        copy(status = ComposerStatus.Sending, serverText = "", attachNote = "", attemptAtMs = if (unconfirmed) attemptAtMs else atMs)

    /** Says that Retry can send the message a second time, as soon as the PC can have forgotten its ID. */
    fun noteOldAttempt(nowMs: Long): Composer =
        if (!unconfirmed || retryCanRepeat || nowMs - attemptAtMs < MESSAGE_ID_KNOWN_MS) this
        else copy(status = ComposerStatus.Failed, serverText = "", retryCanRepeat = true)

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
        is MessageReply.Failed -> copy(status = ComposerStatus.Failed, serverText = reply.message, unconfirmed = true,
            attachments = attachments.map { it.copy(progress = null) })
        null -> copy(status = ComposerStatus.Failed, unconfirmed = true, attachments = attachments.map { it.copy(progress = null) })
    }

    fun canSend(limit: Int = MESSAGE_LIMIT): Boolean =
        !locked && draft.codePointCount(0, draft.length) <= limit && (draft.isNotBlank() || attachments.isNotEmpty())

    /** True only when the server refused the send because the session is not open on the PC. */
    fun isNotLiveRefusal(): Boolean = status == ComposerStatus.Refused && serverText == "Open the session on the PC to send a message."

    /** The state line under the field; [working] adds the wait note to Sent, [atPrompt] the send-only row's line. */
    fun note(working: Boolean, atPrompt: Boolean = false): String? = when (status) {
        ComposerStatus.Ready -> null
        ComposerStatus.Sending -> MESSAGE_SENDING
        ComposerStatus.Sent -> if (atPrompt) MESSAGE_SENT_AT_PROMPT else if (working) MESSAGE_SENT_WORKING else MESSAGE_SENT
        // A failure that may have reached the session shows the server text when it has one.
        ComposerStatus.Failed -> if (retryCanRepeat) MESSAGE_FAILED_OLD else serverText.ifBlank { MESSAGE_FAILED }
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

/** The words in the empty field: the label as an invitation, so `Message (not the answer)` reads `Write a message (not the answer)`. */
internal fun composerHint(messageLabel: String): String = messageLabel.replace("Message", "Write a message")

/**
 * The composer at the bottom of the chat: the mention list, the counter and status lines, and the input row (the multi-line
 * field with its Attach button, and Send). [field] is the field's value with its cursor, which the mention list reads;
 * [onPick] inserts a mention of one item, and [onDismissMention] closes the list. While a message is [sending], the field takes the
 * next text and Send waits. [unsent] messages show above the field, each with its error and its own Retry.
 */
@Composable
internal fun MessageComposer(composer: Composer, working: Boolean, field: TextFieldValue, mention: Mention,
    limit: Int, onField: (TextFieldValue) -> Unit, onPick: (MentionItem) -> Unit,
    onSend: () -> Unit, atPrompt: Boolean = false,
    attach: Boolean = false, onAttach: (AttachmentKind) -> Unit = {}, onRemoveAttachment: (String) -> Unit = {},
    onDismissMention: () -> Unit = {}, showRefusalOpen: Boolean = false, openingOnPc: Boolean = false,
    openOnPcNote: String = "", onOpenOnPc: () -> Unit = {}, cannotReachPc: Boolean = false,
    messageLabel: String = "Message", sending: Boolean = composer.locked, unsent: List<Composer> = emptyList(),
    onRetryUnsent: (Composer) -> Unit = {}, onRemoveUnsent: (Composer) -> Unit = {}, modifier: Modifier = Modifier) {
    val colors = activityColors()
    val disabledSend = remember(colors) { disabledSendButtonColors(colors) }
    var attachMenu by remember { mutableStateOf(false) }
    var focused by remember { mutableStateOf(false) }
    val refusalOpen = showRefusalOpen && composer.isNotLiveRefusal()
    val count = composer.draft.codePointCount(0, composer.draft.length)
    val overLimit = count > limit
    val atLimit = count == limit
    // From the bottom, so the input row and the newest line stay in place while the lines above them grow in.
    val reduced = rememberReducedMotion()
    val attachmentKeys = composer.attachments.map { it.key }
    var previousKeys by remember { mutableStateOf(attachmentKeys) }
    SideEffect { previousKeys = attachmentKeys }
    val growth = if (reduced || attachmentKeys != previousKeys) Modifier else
        Modifier.animateContentSize(tween(180, easing = FastOutSlowInEasing), alignment = Alignment.BottomStart)
    val plate = Modifier.background(colors.background, RoundedCornerShape(8.dp)).padding(horizontal = 8.dp)
    Column(modifier.fillMaxWidth().then(growth)
        .padding(horizontal = 16.dp, vertical = 8.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp)) {
        if (mention.shown) MentionList(mention, colors, onPick, onDismissMention)
        for (attempt in unsent) UnsentMessage(attempt, !sending, colors, { onRetryUnsent(attempt) }, { onRemoveUnsent(attempt) })
        if (composer.draftCut) {
            Text(DRAFT_CUT_NOTICE, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp, color = colors.error,
                modifier = plate.semantics { liveRegion = LiveRegionMode.Polite })
        }
        draftCountText(count, limit)?.let { counter ->
            Text(counter, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp,
                color = if (overLimit || atLimit) colors.error else colors.muted, textAlign = TextAlign.End,
                modifier = Modifier.align(Alignment.End).then(plate))
        }
        if (overLimit) {
            Text(draftOverLimitNotice(limit), fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp, color = colors.error,
                modifier = plate.semantics { liveRegion = LiveRegionMode.Polite })
        } else if (atLimit) {
            Box(Modifier.semantics {
                liveRegion = LiveRegionMode.Polite
                contentDescription = draftLimitAnnouncement(limit)
            })
        }
        if (composer.attachments.isNotEmpty()) {
            DraftAttachmentChips(composer.attachments, composer.locked, colors, onRemoveAttachment)
        }
        if (composer.attachNote.isNotEmpty()) Text(composer.attachNote, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp,
            color = colors.muted, modifier = plate.semantics { liveRegion = LiveRegionMode.Polite })
        if (mention.note.isNotEmpty()) Text(mention.note, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp,
            color = colors.muted, modifier = plate.semantics { liveRegion = LiveRegionMode.Polite })
        (if (sending) MESSAGE_SENDING else composer.note(working, atPrompt))?.let { note ->
            if (!sending && composer.noteIsError()) {
                Text(note, fontSize = 13.sp, lineHeight = 20.sp, color = colors.error,
                    modifier = plate.semantics { liveRegion = LiveRegionMode.Polite })
            } else {
                Text(note, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp, color = colors.muted,
                    modifier = plate.semantics { liveRegion = LiveRegionMode.Polite })
            }
        }
        if (!reduced && sending && composer.attachments.none { it.progress != null }) {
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
                modifier = plate.semantics { liveRegion = LiveRegionMode.Polite })
        }
        if (cannotReachPc) Text(CHAT_CANNOT_REACH_PC, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp,
            color = colors.muted, modifier = plate)
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.Bottom, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            val textStyle = MaterialTheme.typography.bodyMedium.copy(color = colors.text)
            val fieldShape = RoundedCornerShape(24.dp)
            // Not disabled while Sending: a disabled field ends the input session and hides the keyboard at each Send. On a row
            // that shows no chat a key typed meanwhile is dropped (Composer.type returns the locked composer, and chatEdit puts the draft back).
            BasicTextField(
                value = field,
                onValueChange = onField,
                maxLines = 6,
                textStyle = textStyle,
                cursorBrush = SolidColor(colors.accent),
                modifier = Modifier.weight(1f).heightIn(min = 48.dp).background(colors.track, fieldShape)
                    .border(1.dp, if (focused) colors.muted else colors.edge, fieldShape)
                    .onFocusChanged { focused = it.isFocused }
                    .semantics { contentDescription = messageLabel },
                decorationBox = { innerTextField ->
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        if (attach) {
                            Box {
                                IconButton(onClick = { attachMenu = true }, enabled = !composer.locked,
                                    modifier = Modifier.size(40.dp)) {
                                    Icon(Icons.Default.Add, contentDescription = "Attach file", modifier = Modifier.size(22.dp),
                                        tint = if (composer.locked) colors.muted.copy(alpha = .5f) else colors.muted)
                                }
                                DropdownMenu(expanded = attachMenu, onDismissRequest = { attachMenu = false }) {
                                    Text(attachLimitsLine(), fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp,
                                        color = colors.muted, modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp))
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
                        } else Spacer(Modifier.width(16.dp))
                        Box(Modifier.weight(1f).padding(vertical = 12.dp)) {
                            if (field.text.isEmpty()) Text(composerHint(messageLabel), style = textStyle, color = colors.muted)
                            innerTextField()
                        }
                        Spacer(Modifier.width(16.dp))
                    }
                },
            )
            val retry = composer.status == ComposerStatus.Failed
            val canSend = !sending && composer.canSend(limit)
            val sendFill = sendColor(if (!canSend) disabledSend.container else if (refusalOpen) colors.background else colors.accent, reduced)
            val sendLabel = sendColor(if (!canSend) disabledSend.content else if (refusalOpen) colors.accent else colors.background, reduced)
            FilledIconButton(onClick = onSend, enabled = canSend, shape = CircleShape,
                colors = IconButtonDefaults.filledIconButtonColors(
                    containerColor = sendFill,
                    contentColor = sendLabel,
                    disabledContainerColor = sendFill,
                    disabledContentColor = sendLabel),
                modifier = Modifier.size(48.dp).then(if (refusalOpen) Modifier.border(1.dp, colors.edge, CircleShape) else Modifier)) {
                Icon(if (retry) Icons.Default.Refresh else Icons.AutoMirrored.Filled.Send,
                    contentDescription = if (retry) "Retry" else "Send", modifier = Modifier.size(22.dp))
            }
        }
    }
}

/** A message that did not go out while the owner wrote a new one: its words, why, Retry with the same message ID, and Remove. */
@Composable
private fun UnsentMessage(attempt: Composer, canRetry: Boolean, colors: ActivityColors, onRetry: () -> Unit, onRemove: () -> Unit) {
    Row(Modifier.fillMaxWidth().background(colors.background, RoundedCornerShape(8.dp)).padding(start = 8.dp),
        verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f).semantics(mergeDescendants = true) { liveRegion = LiveRegionMode.Polite }) {
            Text(attempt.draft.trim().ifEmpty { attempt.attachments.joinToString { it.name } }, fontSize = 12.sp, lineHeight = 18.sp,
                letterSpacing = 0.sp, color = colors.text, maxLines = 2, overflow = TextOverflow.Ellipsis)
            attempt.note(working = false)?.let {
                Text(it, fontSize = 13.sp, lineHeight = 20.sp, color = colors.error)
            }
        }
        IconButton(onClick = onRetry, enabled = canRetry) {
            Icon(Icons.Default.Refresh, contentDescription = "Retry the earlier message", modifier = Modifier.size(22.dp),
                tint = if (canRetry) colors.accent else colors.muted)
        }
        IconButton(onClick = onRemove) {
            Icon(Icons.Default.Close, contentDescription = "Remove the earlier message", modifier = Modifier.size(18.dp), tint = colors.muted)
        }
    }
}

@Composable
private fun DraftAttachmentChips(items: List<PickedAttachment>, locked: Boolean, colors: ActivityColors,
    onRemove: (String) -> Unit) {
    val reducedMotion = rememberReducedMotion()
    FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp)) {
        for (item in items) {
            val sizeLabel = if (item.size >= 0L) ", ${fileSizeText(item.size)}" else ""
            val progressLabel = item.progress?.let { " · ${(it.coerceIn(0f, 1f) * 100f).roundToInt()}%" }.orEmpty()
            Column(Modifier.background(colors.background, RoundedCornerShape(6.dp))
                .border(1.dp, colors.divider, RoundedCornerShape(6.dp))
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
                    val bar = Modifier.width(120.dp).padding(bottom = 2.dp)
                    val progress = { ratio.coerceIn(0f, 1f) }
                    if (reducedMotion) LinearProgressIndicator(progress = progress, modifier = bar.height(2.dp),
                        color = colors.accent, trackColor = colors.track)
                    else LinearWavyProgressIndicator(progress = progress, modifier = bar,
                        color = colors.accent, trackColor = colors.track)
                }
            }
        }
    }
}
