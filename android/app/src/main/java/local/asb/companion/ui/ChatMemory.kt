package local.asb.companion.ui

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import local.asb.companion.data.ChatAttachment
import local.asb.companion.data.ChatTurn
import local.asb.companion.net.AsbApi
import local.asb.companion.net.UploadReply

/**
 * What the app keeps of the chats between two visits: the last turns by engine and row ID, and the drafts by row ID only, because a
 * row of a third machine has the same ID on each engine. In memory only: never saved, logged, or in a notification. A send runs in
 * [scope], so it ends also when its chat closes.
 */
internal class ChatMemory(val scope: CoroutineScope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)) {
    private val drafts = mutableMapOf<String, ChatDraft>()
    /** Held by the one upload of the phone that runs. */
    val uploading = Mutex()
    /** The chats that were read last, the newest at the end. */
    private val lastRead = LinkedHashMap<Pair<String, String>, LastRead>()

    fun lastRead(engine: String, id: String): LastRead? = lastRead[engine to id]

    /** Keeps what the chat shows after a read. A failed read keeps the last good one, and its ETag. */
    fun keep(engine: String, id: String, state: ChatState, history: ChatHistory) {
        // A read that ends after the pairing is gone keeps nothing.
        if (!scope.isActive) return
        val key = engine to id
        when {
            // The switch is for the whole PC, so no other chat of it stays either.
            state.off -> lastRead.keys.removeAll { it.first == engine }
            state.none -> lastRead -= key
            state.reply != null && !state.failed -> {
                lastRead -= key
                lastRead[key] = LastRead(state, history)
                if (lastRead.size > LAST_READ_LIMIT) lastRead -= lastRead.keys.first()
            }
        }
    }

    fun draft(id: String): ChatDraft = drafts.getOrPut(id) { ChatDraft(this, id) }

    /** A closed chat keeps only an unsent text and a running send. Called when its screen closes, and when a send ends. */
    fun tidy(id: String) {
        val draft = drafts[id] ?: return
        if (draft.screens > 0) return
        draft.left()
        if (draft.isEmpty) drafts -= id
    }

    /** The pairing is gone (unpair or revoke): no text stays, and no send goes on. The model of this pairing is not used again. */
    fun clear() {
        scope.cancel()
        drafts.clear()
        lastRead.clear()
    }
}

private const val LAST_READ_LIMIT = 5

/** The turns of a chat with their ETag, and the older pages before them. */
internal data class LastRead(val state: ChatState, val history: ChatHistory)

/** The unsent message of one chat, and its send. One send of a chat runs at a time, and it keeps the engine that it started with. */
internal class ChatDraft(private val memory: ChatMemory, private val id: String) {
    var composer by mutableStateOf(Composer())
    var field by mutableStateOf(TextFieldValue())
    var mention by mutableStateOf(Mention())
    /** The attempt on its way whose text shows as a phone turn, so [composer] is free for the next text. */
    var outgoing by mutableStateOf<Composer?>(null)
        private set
    /** Attempts that the PC refused or did not confirm while [composer] already had a new text. */
    var unsent by mutableStateOf(emptyList<Composer>())
        private set
    /** The turns that sends showed at once, until the chat has the real ones. */
    var pending by mutableStateOf(emptyList<ChatTurn>())
        private set
    /** A new value makes the open chat read again. */
    var readKey by mutableIntStateOf(0)
        private set
    /** After a Sent reply the next read goes to the end too, so the new phone turn shows (not after Failed or Refused). */
    var followSendId: String? = null
    /** The uploads that run or wait, by file key, each with its engine. */
    private val uploads = mutableMapOf<String, Pair<String, Deferred<String?>>>()

    /** The screens that show this chat now. */
    var screens = 0

    val sends: Boolean get() = outgoing != null || composer.locked
    val isEmpty: Boolean get() = !sends && unsent.isEmpty() && composer.draft.isEmpty() && composer.attachments.isEmpty()

    fun left() {
        mention = Mention()
        if (composer.status == ComposerStatus.Sent) composer = composer.copy(status = ComposerStatus.Ready)
        if (!sends) {
            pending = emptyList()
            followSendId = null
        }
    }

    /**
     * Sends [attempt] to [engine]: the composer, or one of [unsent] again with the message ID that it has. A chat that
     * [showsTurns], with the last [turns], shows the text as a phone turn at once, and the field is empty for the next text. A
     * send-only row, or a chat that the PC does not show, has no such turn, so its text stays in the locked field until the PC answers.
     */
    fun send(api: AsbApi, engine: String, attempt: Composer, showsTurns: Boolean, turns: List<ChatTurn>?, clock: () -> Long) {
        if (sends) return
        val started = attempt.sending(clock())
        // This is display only: the message ID and Retry do not change.
        val shown = if (showsTurns) pendingPhoneTurn(attempt.draft,
            attempt.attachments.map { ChatAttachment(it.name, it.size.coerceAtLeast(0)) }, turns) else null
        val again = unsent.any { it.messageId == attempt.messageId }
        if (again) removeUnsent(attempt) else if (showsTurns) clearField()
        val freesField = showsTurns || again
        if (freesField) outgoing = started else composer = started
        shown?.let { pending += it }
        mention = Mention()
        memory.scope.launch {
            val ended = deliver(api, engine, clock)
            outgoing = null
            if (ended.status == ComposerStatus.Sent) {
                if (freesField) noteSent() else clearField(ComposerStatus.Sent)
                followSendId = attempt.messageId
            } else {
                // A Failed send can still have arrived: a later read shows its turn, and [showsTurns] makes it Sent.
                pending = pending.filterNot { it === shown }
                giveBack(ended)
            }
            memory.tidy(id)
            // A not-confirmed send may have arrived: the chat reads at once, so [showsTurns] can show Sent.
            if (ended.status != ComposerStatus.Refused) refreshAfterSend { readKey++ }
        }
    }

    /** Corrects the notes of the messages whose ID the PC can have forgotten. */
    fun noteOldAttempts(nowMs: Long) {
        if (!composer.locked) composer = composer.noteOldAttempt(nowMs)
        unsent = unsent.map { it.noteOldAttempt(nowMs) }
    }

    fun removeUnsent(attempt: Composer) { unsent = unsent.filterNot { it.messageId == attempt.messageId } }

    /** The chat shows [turns]: the real turn replaces a pending one, and a not-confirmed message in it is Sent, with no new request. */
    fun showsTurns(turns: List<ChatTurn>) {
        if (pending.isNotEmpty()) pending = pending.filterNot { wanted -> turns.any { chatShowsPending(wanted, it) } }
        if (chatShowsAttempt(composer, composer.attemptAtMs, turns)) clearField(ComposerStatus.Sent)
        val arrived = unsent.filter { chatShowsAttempt(it, it.attemptAtMs, turns) }
        if (arrived.isNotEmpty()) {
            unsent -= arrived.toSet()
            noteSent()
        }
    }

    /** Adds picked files. Each one uploads at once, so Send waits only for what is not complete. */
    fun attach(api: AsbApi, engine: String, items: List<PickedAttachment>, clock: () -> Long) {
        val before = composer.attachments
        composer = composer.addAttachments(items)
        for (item in composer.attachments - before.toSet()) {
            val upload = upload(api, engine, item, clock)
            memory.scope.launch {
                val error = upload.await() ?: return@launch
                // After Send the error is the one of the send.
                if (!composer.locked && composer.attachments.any { it.key == item.key }) composer = composer.uploadFailed(error)
            }
        }
    }

    /** Removes a file from the draft and stops its upload. */
    fun removeAttachment(key: String) {
        if (composer.locked) return
        uploads.remove(key)?.second?.cancel()
        composer = composer.removeAttachment(key)
    }

    private suspend fun deliver(api: AsbApi, engine: String, clock: () -> Long): Composer {
        fun attempt() = outgoing ?: composer
        val files = attempt().attachments.indices
        for (index in files) {
            val item = attempt().attachments[index]
            if (item.hasFreshUpload(clock(), engine)) continue
            val running = uploads[item.key]
            val upload = running?.second?.takeIf { running.first == engine }
            // An upload to another engine gives an ID that this one does not know. After its end, the place for an upload is free.
            if (upload == null) running?.second?.cancelAndJoin()
            (upload ?: upload(api, engine, item, clock)).await()?.let { return attempt().uploadFailed(it) }
        }
        // A Retry whose note still says that it sends no duplicate does not go out when the PC can have forgotten the ID.
        val ready = attempt().noteOldAttempt(clock())
        if (!ready.locked) return ready
        return ready.replied(api.sendMessage(id, ready.messageId, ready.draft, engine, ready.attachments.mapNotNull { it.uploadedId }))
    }

    /** Uploads [item] to [engine] when no other upload of the phone runs: the PC takes one at a time. Gives the error text, or null. */
    private fun upload(api: AsbApi, engine: String, item: PickedAttachment, clock: () -> Long): Deferred<String?> {
        // Lazy, so that it is in the map before it runs and its end removes it.
        val upload = memory.scope.async(start = CoroutineStart.LAZY) {
            try {
                memory.uploading.withLock {
                    change { it.attachmentProgress(item.key, 0f) }
                    val bytes = item.readBytes()
                    if (bytes != null && bytes.size > MAX_ATTACHMENT_BYTES) return@async ATTACH_TOO_LARGE_LINE
                    if (bytes == null || bytes.isEmpty()) return@async ATTACH_UPLOAD_FAILED
                    val reply = api.uploadFile(engine, item.name, bytes) { ratio ->
                        memory.scope.launch { change { it.attachmentProgress(item.key, ratio) } }
                    }
                    when (reply) {
                        is UploadReply.Uploaded -> {
                            change { it.attachmentUploaded(item.key, reply.fileId, clock(), engine) }
                            null
                        }
                        is UploadReply.Failed -> reply.message.ifBlank { ATTACH_UPLOAD_FAILED }
                    }
                }
            } finally {
                uploads -= item.key
            }
        }
        uploads[item.key] = engine to upload
        upload.start()
        return upload
    }

    /** A file can go from the field to a send while it uploads, so each text gets the change; the file key selects its file. */
    private fun change(edit: (Composer) -> Composer) {
        composer = edit(composer)
        outgoing = outgoing?.let(edit)
        unsent = unsent.map(edit)
    }

    /** The text of a failed [attempt] goes back into an empty field. With a new text in the field, both texts stay. */
    private fun giveBack(attempt: Composer) {
        if (!composer.locked && (composer.draft.isNotBlank() || composer.attachments.isNotEmpty())) unsent += attempt
        else {
            composer = attempt
            field = TextFieldValue(attempt.draft, selection = TextRange(attempt.draft.length))
        }
    }

    /** Sent shows over a new text too, but not over its error. */
    private fun noteSent() {
        if (composer.status == ComposerStatus.Ready) composer = composer.copy(status = ComposerStatus.Sent)
    }

    private fun clearField(status: ComposerStatus = ComposerStatus.Ready) {
        composer = Composer(status = status)
        field = TextFieldValue()
        mention = Mention()
    }
}
