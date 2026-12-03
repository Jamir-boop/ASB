package local.asb.companion.ui

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import java.util.concurrent.atomic.AtomicBoolean
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonPrimitive
import local.asb.companion.data.ChatReply
import local.asb.companion.data.ChatTurn
import local.asb.companion.data.Store
import local.asb.companion.data.Thread
import local.asb.companion.net.AsbApi
import local.asb.companion.net.AsbError
import local.asb.companion.net.MessageReply
import local.asb.companion.net.UploadReply
import local.asb.companion.net.VoiceReply

/** The words of the states of the chat screen; Off, NoChat, and Failed as the contract names them. */
const val CHAT_OFF = "Turn on Send message text to phones on the PC to see the chat."
const val CHAT_NONE = "This session has no chat to show."
const val CHAT_FAILED = "Cannot load the chat. Retrying."
const val CHAT_OLDER = "Older turns are not shown."

/** The label of a phone turn on the user side. */
const val PHONE_TURN_LABEL = "You, from the phone"

/** The title of the chat top bar while the board row has no title or is gone. */
const val CHAT_TITLE = "Chat"

/** The Open on PC button of a not-live local row, and the lines around it. */
const val OPEN_ON_PC = "Open on PC"
const val OPENING = "Opening…"
/** The open error text of the list, reused word for word (SessionsViewModel and the board reply). */
const val OPEN_FAILED = "ASB did not open this session. Try again."

/** The poll period of the chat screen while it shows. */
const val CHAT_POLL_MS = 5_000L

/** The line above the composer of a send-only row: ASB reads no agy chat, so only the field shows. */
const val SEND_ONLY_NOTE = "Chat history is not read for Antigravity CLI sessions. Messages are typed into the session on the PC."

/**
 * Whether the screen shows a chat to read. An agy row (`antigravity`) opens this screen to send only: ASB reads no agy chat.
 */
fun chatReadable(row: Thread?): Boolean = row?.provider != "antigravity"

/**
 * What the screen shows: the last good [reply] (turns and more) and the ETag of its 200 reply, the switch off, no chat, or a
 * failed read. The tag lives only in this screen state: it is gone when the screen closes.
 */
internal data class ChatState(val reply: ChatReply? = null, val off: Boolean = false, val none: Boolean = false,
    val failed: Boolean = false, val etag: String? = null)

/**
 * The state after a poll gave [result]: Off drops the text at once, NoChat and Failed keep the last turns, a failed first read
 * shows the retry note alone, and NotModified (304) keeps the last state exactly as it is (no flicker, no failed note).
 */
internal fun chatStateAfter(state: ChatState, result: AsbApi.ChatResult): ChatState = when (result) {
    is AsbApi.ChatResult.Shown -> ChatState(reply = result.reply, etag = result.etag)
    AsbApi.ChatResult.Off -> ChatState(off = true)
    AsbApi.ChatResult.NoChat -> ChatState(none = true)
    AsbApi.ChatResult.Failed -> ChatState(reply = state.reply, failed = true)
    AsbApi.ChatResult.NotModified -> state
}

/**
 * The chats of [load] now and then every [CHAT_POLL_MS] until the collection stops, as the screen shows and leaves. [initial]
 * keeps the turns of a read before a restarted poll (after a send), so a failed read there keeps them too. `load` gets the ETag
 * of the last 200 reply (null before one), and a 304 keeps it.
 */
internal fun chatPolls(initial: ChatState = ChatState(), load: suspend (String?) -> AsbApi.ChatResult): Flow<ChatState> = flow {
    var state = initial
    while (true) {
        state = chatStateAfter(state, load(state.etag))
        emit(state)
        delay(CHAT_POLL_MS)
    }
}

/**
 * Whether the chat shows the Open on PC button: only for a not-live local row that the PC can open. A member row, any other
 * reason (`relay`, `unsupported`, or none from an older PC), a missing `canOpen`, and a live row show none.
 */
fun openOnPcOffered(row: Thread?): Boolean = row != null && row.canMessage == false &&
    row.messageReason == "not-live" && row.canOpen && !row.id.startsWith("m:")

/** The composer, the field, and the mention list after an edit of the field. */
internal data class ChatEdit(val composer: Composer, val field: TextFieldValue, val mention: Mention)

/** An edit of the field: the composer keeps the draft (Send reads it), and the field shows the draft that the limit leaves. */
internal fun chatEdit(composer: Composer, mention: Mention, value: TextFieldValue, sessions: List<Thread>): ChatEdit {
    val typed = composer.type(value.text)
    val field = if (typed.draft == value.text) value else value.copy(text = typed.draft,
        selection = TextRange(value.selection.end.coerceAtMost(typed.draft.length)))
    return ChatEdit(typed, field, mentionAfterEdit(mention, typed.draft, minOf(value.selection.end, typed.draft.length), sessions))
}

/**
 * The chat view of a Claude Desktop Code session: turns oldest first, a poll every [CHAT_POLL_MS] while the screen shows, and the
 * text in screen state only (no saved state, no file, no log). [row] is the dashboard row of the session, which offers the
 * composer while its `canMessage` is true; a null row (the row left the board) shows no composer. [sessions] is the dashboard's
 * session list, which gives the `@` mention list its rows. [makeVoiceAudio] builds the screen's mic (a fake in tests) only when
 * the first mic tap needs it.
 */
@Composable
fun ChatScreen(api: AsbApi, engine: String, id: String, row: Thread?, sessions: List<Thread>, onBack: () -> Unit,
    makeVoiceAudio: (Context) -> VoiceAudio = { context -> DeviceVoiceAudio(context, api, engine) },
    voiceClock: () -> Long = System::currentTimeMillis,
    pickAttachments: ((AttachmentKind, (List<PickedAttachment>) -> Unit) -> Unit)? = null) {
    val colors = activityColors()
    val context = LocalContext.current
    // The paired PC's name, as the list banner names it; a member engine's own name comes first.
    val serverName = remember(context) { Store(context).serverName }
    var state by remember(id) { mutableStateOf(ChatState()) }
    // The Open on PC button: its run, the line under it, and the `Opened on` name after a run succeeds.
    var opening by remember(id) { mutableStateOf(false) }
    var openNote by remember(id) { mutableStateOf("") }
    var composer by remember(id) { mutableStateOf(Composer()) }
    var field by remember(id) { mutableStateOf(TextFieldValue()) }
    var mention by remember(id) { mutableStateOf(Mention()) }
    // The tool runs that the user opened, keyed by the `atMs` of their first item; leaving the screen forgets them.
    var openRuns by remember(id) { mutableStateOf(emptySet<Long>()) }
    // The voice state, its audio, and the recording time it shows; hello `transcribe` turns the mic on.
    var voice by remember(id) { mutableStateOf(VoiceState()) }
    var voiceAudio by remember(id) { mutableStateOf<VoiceAudio?>(null) }
    var voiceElapsed by remember(id) { mutableLongStateOf(0L) }
    var transcribe by remember(id) { mutableStateOf(false) }
    var filesAvailable by remember(id) { mutableStateOf(false) }
    val voiceLatest = rememberUpdatedState(voice)
    val audioLatest = rememberUpdatedState(voiceAudio)
    val composerLatest = rememberUpdatedState(composer)
    val mentionLatest = rememberUpdatedState(mention)
    val lifecycleVoice = LocalLifecycleOwner.current.lifecycle
    // Back closes the mention list first; a second Back leaves the chat.
    BackHandler(enabled = mention.shown) { mention = Mention(pickedToken = mention.pickedToken) }
    BackHandler(enabled = !mention.shown, onBack = onBack)
    // A send restarts the poll: once at once, and once more after 2 s.
    var pollKey by remember(id) { mutableIntStateOf(0) }
    val scope = rememberCoroutineScope()
    val list = rememberLazyListState()
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    // The first reply opens at its newest turn; a later poll keeps the place.
    var opened by remember(id) { mutableStateOf(false) }
    val latest = rememberUpdatedState(state)
    LaunchedEffect(engine) {
        transcribe = api.transcribeAvailable(engine)
        filesAvailable = api.filesAvailable(engine)
    }
    // One upload at a time: a second tick while the state change has not reached composition must not upload again.
    val uploading = remember(id) { AtomicBoolean(false) }
    // Stops the recording and uploads it; Stop and the 4 min limit both come here. A failed stop never uploads.
    val transcribeRecording = {
        if (voiceLatest.value.phase == VoicePhase.Recording && uploading.compareAndSet(false, true)) {
            audioLatest.value?.stop()
            voice = voiceLatest.value.stop()
            scope.launch {
                val reply = audioLatest.value?.transcribe() ?: VoiceReply.Failed()
                val text = reply as? VoiceReply.Text
                if (text != null && text.text.isNotBlank()) {
                    // The text joins the draft as it is when the upload ends, through chatEdit so the composer keeps it.
                    val next = composerLatest.value.append(text.text).draft
                    val edit = chatEdit(composerLatest.value, mentionLatest.value,
                        TextFieldValue(next, selection = TextRange(next.length)), sessions)
                    composer = edit.composer
                    field = edit.field
                    mention = edit.mention
                    voice = VoiceState()
                } else {
                    // The app shows `No speech found.` for an empty text; every other failure shows the server text.
                    voice = VoiceState().note(if (text != null) VOICE_NO_SPEECH
                        else (reply as? VoiceReply.Failed)?.message.orEmpty())
                }
                uploading.set(false)
            }
        }
    }
    // A recording lives only while this screen is in front: leaving it drops the recording and its file.
    LaunchedEffect(id, lifecycleVoice) {
        lifecycleVoice.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            try {
                while (true) {
                    delay(VOICE_TICK_MS)
                    voiceElapsed = voiceLatest.value.elapsedMs(voiceClock())
                    if (voiceLatest.value.atLimit(voiceClock())) transcribeRecording()
                }
            } finally {
                if (voiceLatest.value.phase == VoicePhase.Recording) {
                    audioLatest.value?.cancel()
                    voice = VoiceState()
                }
            }
        }
    }
    // A send-only row (an agy session) reads no chat: no /chat request, and the note above the composer explains it.
    val readable = chatReadable(row)
    LaunchedEffect(api, engine, id, lifecycle, pollKey, readable) {
        if (!readable) return@LaunchedEffect
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            // An older PC sends no chatTools flag: then the chat asks without `tools=1`.
            val tools = api.chatTools(engine)
            chatPolls(latest.value) { etag -> api.chat(id, engine, tools = tools, etag = etag) }.collect { next ->
                state = next
                val turns = next.reply?.turns
                if (turns != null && turns.isNotEmpty() && !opened) {
                    opened = true
                    repeat(2) { withFrameNanos {} }
                    // The optional `more` line comes first in the list, then one item per entry.
                    list.scrollToItem((if (next.reply.more) 1 else 0) + chatEntries(turns).lastIndex)
                }
            }
        }
    }
    // The permission is asked at the first mic tap, never at start; a denial shows the one contract line.
    val startRecording = {
        val audio = voiceAudio ?: makeVoiceAudio(context).also { voiceAudio = it }
        try {
            deleteVoiceFile(context.cacheDir)
            audio.start()
            voice = VoiceState().start(voiceClock())
            voiceElapsed = 0L
        } catch (_: Exception) {
            audio.cancel()
            voice = VoiceState().note(VOICE_FAILED_LINE)
        }
    }
    val micPermission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted) startRecording() else voice = VoiceState().note(VOICE_PERMISSION_LINE)
    }
    val onMic = {
        if (context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) startRecording()
        else micPermission.launch(Manifest.permission.RECORD_AUDIO)
    }
    // System photo picker (images) and document picker (other types): no storage permission, no camera in v1.
    val photoPicker = rememberLauncherForActivityResult(
        ActivityResultContracts.PickMultipleVisualMedia(MAX_ATTACHMENT_COUNT),
    ) { uris ->
        if (uris.isNotEmpty()) composer = composerLatest.value.addAttachments(uris.map { resolvePickedUri(context, it) })
    }
    val filePicker = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        if (uris.isNotEmpty()) composer = composerLatest.value.addAttachments(uris.map { resolvePickedUri(context, it) })
    }
    val onAttach: (AttachmentKind) -> Unit = { kind ->
        if (composerLatest.value.attachments.size >= MAX_ATTACHMENT_COUNT) {
            composer = composerLatest.value.copy(attachNote = ATTACH_LIMIT_LINE)
        } else if (pickAttachments != null) {
            pickAttachments(kind) { picked -> composer = composerLatest.value.addAttachments(picked) }
        } else {
            when (kind) {
                AttachmentKind.Photo -> photoPicker.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly))
                AttachmentKind.File -> filePicker.launch(arrayOf("*/*"))
            }
        }
    }
    val working = row?.state == "working"
    Scaffold(contentWindowInsets = SafeContentInsets, topBar = {
        ChatTopBar(chatBarTitle(row), chatBarSubtitle(row), chatBarSubtitleSpeech(row), onBack)
    }) { padding ->
        Column(Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding).background(colors.background)) {
            val notice = when {
                // A send-only row (an agy session) has no chat to read: it says so once.
                !readable -> SEND_ONLY_NOTE
                state.off -> CHAT_OFF
                state.none -> CHAT_NONE
                state.failed -> CHAT_FAILED
                else -> null
            }
            notice?.let {
                Text(it, fontSize = 12.sp, color = colors.muted, modifier = Modifier.padding(horizontal = 16.dp, vertical = 16.dp)
                    .semantics { liveRegion = LiveRegionMode.Polite })
            }
            state.reply?.let { reply ->
                // The weight goes on the Column's direct child; on the inner list it would not reach the Column, and the list
                // would push the composer off the screen.
                SelectionContainer(Modifier.weight(1f)) {
                    LazyColumn(state = list, modifier = Modifier.fillMaxSize(), contentPadding = PaddingValues(16.dp),
                        verticalArrangement = Arrangement.spacedBy(10.dp)) {
                        if (reply.more) item(key = "more") {
                            Text(CHAT_OLDER, fontSize = 12.sp, color = colors.muted, modifier = Modifier.fillMaxWidth(),
                                textAlign = TextAlign.Center)
                        }
                        val entries = chatEntries(reply.turns)
                        itemsIndexed(entries, key = { index, _ -> "turn$index" }) { index, entry ->
                            if (index > 0) HorizontalDivider(Modifier.padding(bottom = 10.dp), thickness = 1.dp,
                                color = colors.divider)
                            when (entry) {
                                is ChatEntry.Text -> ChatTurnRow(entry.turn, colors)
                                is ChatEntry.Tools -> ChatToolRun(entry, entry.key in openRuns, onToggle = {
                                    openRuns = if (entry.key in openRuns) openRuns - entry.key else openRuns + entry.key
                                }, colors = colors)
                            }
                        }
                    }
                }
            }
            val canMessage = row?.canMessage
            when {
                canMessage == true -> MessageComposer(composer, working, field, mention, atPrompt = !readable, mic = transcribe, voice = voice,
                    voiceElapsedMs = voiceElapsed, onMic = onMic, onVoiceStop = transcribeRecording, onVoiceCancel = {
                        voiceLatest.value.takeIf { it.phase == VoicePhase.Recording }?.let {
                            audioLatest.value?.cancel()
                            voice = VoiceState()
                        }
                    }, attach = filesAvailable && row.canAttach, onAttach = onAttach,
                    onRemoveAttachment = { key -> composer = composer.removeAttachment(key) },
                    onField = {
                    val edit = chatEdit(composer, mention, it, sessions)
                    composer = edit.composer
                    field = edit.field
                    mention = edit.mention
                }, onPick = { item ->
                    val next = mentionInsert(field.text, mention, item)
                    if (next == null) mention = Mention(note = MENTION_TOO_LONG)
                    else {
                        val cursor = mention.start + mentionToken(item).length + 1
                        field = TextFieldValue(next, selection = TextRange(cursor))
                        composer = composer.type(next)
                        mention = Mention(pickedToken = mentionToken(item))
                    }
                }, onSend = {
                    if (composer.canSend()) {
                        val attempt = composer
                        composer = composer.sending()
                        mention = Mention()
                        scope.launch {
                            var current = attempt
                            val fileIds = mutableListOf<String>()
                            for (item in attempt.attachments) {
                                if (item.hasFreshUpload(voiceClock())) {
                                    fileIds += item.uploadedId!!
                                    continue
                                }
                                composer = composer.attachmentProgress(item.key, 0f)
                                val bytes = item.readBytes()
                                if (bytes == null || bytes.isEmpty() || bytes.size > MAX_ATTACHMENT_BYTES) {
                                    val error = if (bytes != null && bytes.size > MAX_ATTACHMENT_BYTES) ATTACH_TOO_LARGE_LINE
                                        else ATTACH_UPLOAD_FAILED
                                    composer = current.uploadFailed(error)
                                    return@launch
                                }
                                val uploaded = api.uploadFile(engine, item.name, bytes) { ratio ->
                                    scope.launch { composer = composer.attachmentProgress(item.key, ratio) }
                                }
                                when (uploaded) {
                                    is UploadReply.Uploaded -> {
                                        val doneAt = voiceClock()
                                        current = current.attachmentUploaded(item.key, uploaded.fileId, doneAt)
                                        composer = current.sending()
                                        fileIds += uploaded.fileId
                                    }
                                    is UploadReply.Failed -> {
                                        composer = current.uploadFailed(uploaded.message)
                                        return@launch
                                    }
                                }
                            }
                            val reply = api.sendMessage(id, attempt.messageId, attempt.draft, engine, fileIds)
                            composer = current.sending().replied(reply)
                            if (reply == MessageReply.Sent) {
                                field = TextFieldValue()
                                mention = Mention()
                                refreshAfterSend { pollKey++ }
                            }
                            // The field and its state line are the composer's; the chat itself reads again.
                        }
                    }
                })
                // An older PC sends no canMessage field: no composer and no line.
                canMessage == false -> {
                    messageReasonLine(row.messageReason)?.let {
                        Text(it, fontSize = 12.sp, color = colors.muted,
                            modifier = Modifier.padding(horizontal = 16.dp, vertical = 16.dp)
                                .semantics { liveRegion = LiveRegionMode.Polite })
                    }
                    if (openOnPcOffered(row)) {
                        Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp).padding(bottom = 16.dp),
                            verticalArrangement = Arrangement.spacedBy(6.dp)) {
                            Button(onClick = {
                                if (!opening) {
                                    opening = true
                                    openNote = ""
                                    scope.launch {
                                        try {
                                            val reply = api.action(id, "open", "{}", engine)
                                            if (reply["opened"] != JsonPrimitive(true))
                                                throw AsbError.Server(OPEN_FAILED)
                                            openNote = "Opened on ${api.engineName(engine) ?: serverName.ifEmpty { "the PC" }}"
                                        } catch (cause: AsbError) {
                                            openNote = cause.message.orEmpty()
                                        } finally {
                                            opening = false
                                        }
                                    }
                                }
                            }, enabled = !opening, shape = MaterialTheme.shapes.small,
                                modifier = Modifier.heightIn(min = 48.dp)) {
                                Text(if (opening) OPENING else OPEN_ON_PC, fontSize = 13.sp, fontWeight = FontWeight.Bold)
                            }
                            if (openNote.isNotEmpty()) Text(openNote, fontSize = 11.sp, color = colors.muted,
                                modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite })
                        }
                    }
                }
            }
        }
    }
}

/** The text of a turn that the owner sent from the phone: without its first line, the `[Sent from the owner's phone ...]` line. */
internal fun phoneTurnText(text: String): String = text.substringAfter("\n", "")

/** The label above a turn: `You` for the owner, `You, from the phone`, the peer's name, or `Claude`. */
internal fun chatTurnLabel(turn: ChatTurn): String = when {
    turn.fromPhone -> PHONE_TURN_LABEL
    turn.role == "peer" -> turn.name
    turn.role == "assistant" -> "Claude"
    else -> "You"
}

/** The owner's own labels take the accent color; a peer and Claude take the muted one. */
internal fun chatTurnLabelIsYours(turn: ChatTurn): Boolean = turn.fromPhone || turn.role == "user"

/** The title of the chat top bar: the row title on one line, or [CHAT_TITLE] when the row is gone or its title is blank. */
internal fun chatBarTitle(row: Thread?): String =
    row?.title?.replace(WHITESPACE, " ")?.trim()?.ifEmpty { null } ?: CHAT_TITLE

/**
 * The machine of a member row after its title, as the list shows it: its name, or `another machine` when the name is empty,
 * then ` · ` and the model label when there is one.
 */
internal fun chatBarSubtitle(row: Thread?): String {
    if (row == null) return ""
    return listOfNotNull(rowWhere(row).second.ifEmpty { null }, modelLabel(row.model, row.effort).ifEmpty { null })
        .joinToString(" · ")
}

/** The same subtitle for TalkBack: the machine, then `Model <name>, effort <effort>` when the row holds one. */
internal fun chatBarSubtitleSpeech(row: Thread?): String {
    if (row == null) return ""
    return listOfNotNull(rowWhere(row).second.ifEmpty { null }, modelSpoken(row.model, row.effort).ifEmpty { null })
        .joinToString(", ")
}

private val WHITESPACE = Regex("""[\u0009-\u000D\u001C-\u0020\u0085\u00A0\u1680\u2000-\u200A\u2028\u2029\u202F\u205F\u3000]+""")

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ChatTopBar(title: String, subtitle: String, subtitleSpeech: String, onBack: () -> Unit) {
    val colors = activityColors()
    TopAppBar(windowInsets = SafeTopBarInsets, title = {
        Column {
            Text(title, maxLines = 1, overflow = TextOverflow.Ellipsis)
            if (subtitle.isNotEmpty()) Text(subtitle, fontSize = 12.sp, color = colors.muted, maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                // TalkBack reads the words above; the text stays for tests and selection.
                modifier = if (subtitleSpeech == subtitle) Modifier else Modifier.semantics {
                    contentDescription = subtitleSpeech
                })
        }
    }, navigationIcon = {
        IconButton(onClick = onBack) { Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back") }
    })
}

/**
 * One turn, full width: the label line, then the Markdown body. A turn that the owner sent from the phone keeps
 * [PHONE_TURN_LABEL] and its text without the first line. The engine text of a cut turn ends with … itself.
 */
@Composable
private fun ChatTurnRow(turn: ChatTurn, colors: ActivityColors) {
    Column(Modifier.fillMaxWidth().semantics(mergeDescendants = true) {}) {
        Text(chatTurnLabel(turn), fontSize = 11.sp,
            color = if (chatTurnLabelIsYours(turn)) colors.accent else colors.muted)
        val body = if (turn.fromPhone) phoneTurnText(turn.text) else turn.text
        if (body.isNotEmpty() || turn.attachments.isEmpty()) ChatMarkdown(body, colors)
        if (turn.attachments.isNotEmpty()) AttachmentChips(turn.attachments, colors)
    }
}
