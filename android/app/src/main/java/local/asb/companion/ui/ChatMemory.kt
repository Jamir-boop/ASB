package local.asb.companion.ui

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.text.input.TextFieldValue
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import local.asb.companion.data.ChatAttachment
import local.asb.companion.data.ChatTurn
import local.asb.companion.net.AsbApi
import local.asb.companion.net.MessageReply
import local.asb.companion.net.UploadReply

/**
 * What the app keeps of the chats between two visits, by engine and row ID. In memory only: never saved, logged, or in a
 * notification. A send runs in [scope], so it ends also when its chat closes.
 */
internal class ChatMemory(val scope: CoroutineScope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)) {
    private val drafts = mutableMapOf<Pair<String, String>, ChatDraft>()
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

    fun draft(engine: String, id: String): ChatDraft = drafts.getOrPut(engine to id) { ChatDraft(scope, engine, id) }

    /** The screen of the chat closed: only an unsent text and a running send stay. */
    fun left(engine: String, id: String) {
        val draft = drafts[engine to id] ?: return
        draft.left()
        if (draft.isEmpty) drafts -= engine to id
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

/** The unsent message of one chat, and its send. */
internal class ChatDraft(private val scope: CoroutineScope, private val engine: String, private val id: String) {
    var composer by mutableStateOf(Composer())
    var field by mutableStateOf(TextFieldValue())
    var mention by mutableStateOf(Mention())
    /** The turns that sends showed at once, until the chat has the real ones. */
    var pending by mutableStateOf(emptyList<ChatTurn>())
        private set
    /** A new value makes the open chat read again. */
    var readKey by mutableIntStateOf(0)
        private set
    /** After a Sent reply the next read goes to the end too, so the new phone turn shows (not after Failed or Refused). */
    var followSendId: String? = null

    val isEmpty: Boolean get() = composer.draft.isEmpty() && composer.attachments.isEmpty() && !composer.locked

    fun left() {
        mention = Mention()
        if (composer.locked) return
        pending = emptyList()
        if (composer.status == ComposerStatus.Sent) clearField()
    }

    /** Sends the composer. A [readable] chat with the last [turns] shows the text as a phone turn at once. */
    fun send(api: AsbApi, readable: Boolean, turns: () -> List<ChatTurn>?, clock: () -> Long) {
        val attempt = composer.sending(clock())
        composer = attempt
        mention = Mention()
        scope.launch {
            val fileIds = mutableListOf<String>()
            for (item in attempt.attachments) {
                if (item.hasFreshUpload(clock())) {
                    fileIds += item.uploadedId!!
                    continue
                }
                composer = composer.attachmentProgress(item.key, 0f)
                val bytes = item.readBytes()
                if (bytes == null || bytes.isEmpty() || bytes.size > MAX_ATTACHMENT_BYTES) {
                    composer = composer.uploadFailed(if (bytes != null && bytes.size > MAX_ATTACHMENT_BYTES) ATTACH_TOO_LARGE_LINE
                        else ATTACH_UPLOAD_FAILED)
                    return@launch
                }
                val uploaded = api.uploadFile(engine, item.name, bytes) { ratio ->
                    scope.launch { composer = composer.attachmentProgress(item.key, ratio) }
                }
                when (uploaded) {
                    is UploadReply.Uploaded -> {
                        composer = composer.attachmentUploaded(item.key, uploaded.fileId, clock())
                        fileIds += uploaded.fileId
                    }
                    is UploadReply.Failed -> {
                        composer = composer.uploadFailed(uploaded.message)
                        return@launch
                    }
                }
            }
            // The text shows as a phone turn at once. This is display only: the message ID and Retry do not change.
            val shown = pendingPhoneTurn(attempt.draft,
                attempt.attachments.map { ChatAttachment(it.name, it.size.coerceAtLeast(0)) }, turns())
            if (readable) pending += shown
            val reply = api.sendMessage(id, attempt.messageId, attempt.draft, engine, fileIds)
            // A Failed send can still have arrived: a later read shows its turn, and [showsTurns] makes it Sent.
            if (reply != MessageReply.Sent) pending = pending.filterNot { it === shown }
            if (reply == MessageReply.Sent) {
                clearField(ComposerStatus.Sent)
                followSendId = attempt.messageId
            } else composer = composer.replied(reply)
            // A not-confirmed send may have arrived: the chat reads at once, so [showsTurns] can show Sent.
            if (reply !is MessageReply.Refused) refreshAfterSend { readKey++ }
        }
    }

    /** The chat shows [turns]: the real turn replaces a pending one, and a not-confirmed message in it is Sent, with no new request. */
    fun showsTurns(turns: List<ChatTurn>) {
        if (pending.isNotEmpty()) pending = pending.filterNot { wanted -> turns.any { chatShowsPending(wanted, it) } }
        if (chatShowsAttempt(composer, composer.attemptAtMs, turns)) clearField(ComposerStatus.Sent)
    }

    private fun clearField(status: ComposerStatus = ComposerStatus.Ready) {
        composer = Composer(status = status)
        field = TextFieldValue()
        mention = Mention()
    }
}
