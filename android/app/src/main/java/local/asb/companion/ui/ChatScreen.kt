package local.asb.companion.ui

import android.net.Uri
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.EnterTransition
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.animateScrollBy
import androidx.compose.foundation.gestures.scrollBy
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.text.selection.DisableSelection
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedIconButton
import androidx.compose.material3.PlainTooltip
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TooltipAnchorPosition
import androidx.compose.material3.TooltipBox
import androidx.compose.material3.TooltipDefaults
import androidx.compose.material3.rememberTooltipState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.path
import androidx.compose.ui.layout.layout
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.isTraversalGroup
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.traversalIndex
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonPrimitive
import local.asb.companion.data.ChatAttachment
import local.asb.companion.data.ChatReply
import local.asb.companion.data.PhoneApproval
import local.asb.companion.data.PhoneQuestion
import local.asb.companion.data.ChatTurn
import local.asb.companion.data.Store
import local.asb.companion.data.Thread
import local.asb.companion.net.AsbApi
import local.asb.companion.net.AsbError

/** The words of the states of the chat screen; Off, NoChat, and Failed as the contract names them. */
const val CHAT_OFF = "Turn on Send message text to phones on the PC to see the chat."
const val CHAT_NONE = "This session has no chat to show."
const val CHAT_FAILED = "Cannot load the chat. Retrying."
const val CHAT_REFRESH_FAILED = "Showing the last loaded messages. Retrying."
const val CHAT_REFRESH_CHECK = "Check that ASB runs on the PC and that the phone can reach it."
const val CHAT_EMPTY = "No messages yet."
internal const val CHAT_CANNOT_REACH_PC = "Cannot reach the PC. Sending may fail."
private val TranscriptInset = 12.dp
const val CHAT_OLDER = "Older turns are not shown."
/** The last line of a turn that the engine cut. */
internal const val CHAT_TURN_CUT = "The rest of this reply is on the PC."
const val JUMP_TO_LATEST = "Jump to latest"
internal const val JUMP_TO_LATEST_NEW_REPLY = "New reply · Jump to latest"

/** The title of the chat top bar while the board row has no title or is gone. */
const val CHAT_TITLE = "Chat"

/** The Open on PC button of a not-live local row, and the lines around it. */
const val OPEN_ON_PC = "Open on PC"
const val OPENING = "Opening…"
/** The open error text of the list, reused word for word (SessionsViewModel and the board reply). */
const val OPEN_FAILED = "ASB did not open this session. Try again."

/** The poll period of the chat screen while it shows. */
const val CHAT_POLL_MS = 5_000L

/** The poll period while the session works or a sent message is not in the chat yet: a reply and the confirm show sooner. */
const val CHAT_POLL_FAST_MS = 2_000L

internal fun chatPollPeriodMs(sessionWorks: Boolean, sendUnconfirmed: Boolean): Long =
    if (sessionWorks || sendUnconfirmed) CHAT_POLL_FAST_MS else CHAT_POLL_MS

/** The line above the composer of a send-only row: an agy row of a PC without the agy chat reader, so only the field shows. */
const val SEND_ONLY_NOTE = "Chat history is not read for Antigravity CLI sessions. Messages are typed into the session on the PC."

/**
 * Whether the screen shows a chat to read. An agy row (`antigravity`) reads its chat when the PC sets `chat` (the agy transcript
 * reader); without it the screen is send-only.
 */
fun chatReadable(row: Thread?): Boolean = row?.provider != "antigravity" || row.chat == true

internal fun undeliveredNotes(row: Thread?): List<String> = if (row?.provider != "antigravity" || row.remote) emptyList()
else row.undelivered.asReversed().map { note ->
    val reason = when (note.reason) {
        "agy-not-at-stop" -> "The session was not waiting for input."
        "expired-in-mailbox" -> "The session did not stop within an hour."
        "paste-unverified" -> "The text could not be checked in the terminal."
        "receiver-closed" -> "The session closed before it read the message."
        else -> "The session did not take the message."
    }
    "Not delivered at ${formatTime(note.atMs)}: $reason\n\"${note.preview}\""
}

/**
 * What the screen shows: the last good [reply] (turns and more) and the ETag of its 200 reply, the switch off, no chat, or a
 * failed read. The tag stays with its turns, in memory only ([ChatMemory]).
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

private const val CHAT_HISTORY_LIMIT = 300

// A chat opens at its end: the lazy list clamps a first index past the last item to the last item.
private const val PAST_THE_LAST_ITEM = 10_000

/** A rotation keeps the place of a reader who scrolled up. A reader at the end gets a new state, which opens at the end. */
private val AwayFromTheEnd = listSaver<LazyListState, Int>(
    save = { if (it.canScrollForward) listOf(it.firstVisibleItemIndex, it.firstVisibleItemScrollOffset) else emptyList() },
    restore = { (index, offset) -> LazyListState(index, offset) })

internal data class ChatHistory(val prefix: List<ChatTurn> = emptyList(), val older: String? = null,
    val more: Boolean = false) {
    fun shown(newest: ChatReply): ChatReply = if (prefix.isEmpty()) newest else ChatReply(prefix + newest.turns, more, older)

    fun prepend(page: ChatReply, newest: ChatReply): ChatHistory =
        copy(prefix = page.turns + prefix, older = page.older, more = page.more).fit(newest)

    fun refresh(previous: ChatReply?, newest: ChatReply): ChatHistory {
        if (prefix.isEmpty() || previous == null) return this
        val old = previous.turns.filter { it.role != "tool" }
        val new = newest.turns.filter { it.role != "tool" }
        // One common turn gives the place of the new page in the old one. The others can differ: a turn can still be written.
        val common = new.firstOrNull { it in old }
        var texts = if (common == null) -1 else old.indexOf(common) - new.indexOf(common)
        // Turns can be missing between the pages, so the new page starts the history again, with its own older pages.
        if (texts < 0) return ChatHistory()
        // Keep the turns that just fell off the polling window, but let the new reply replace overlapping turns and tools.
        val moved = previous.turns.takeWhile { it.role == "tool" || texts-- > 0 }
        return copy(prefix = prefix + moved).fit(newest)
    }

    private fun fit(newest: ChatReply): ChatHistory {
        var drop = prefix.count { it.role != "tool" } + newest.turns.count { it.role != "tool" } - CHAT_HISTORY_LIMIT
        if (drop < 0) return this
        if (drop == 0) return copy(older = null, more = more || older != null)
        val index = prefix.indexOfFirst { it.role != "tool" && drop-- == 0 }
        return copy(prefix = if (index >= 0) prefix.drop(index) else emptyList(), older = null, more = true)
    }
}

private fun chatEntryKeys(entries: List<ChatEntry>): List<String> {
    val seen = mutableMapOf<Int, Int>()
    return entries.asReversed().map { entry ->
        val key = if (entry is ChatEntry.Tools) entry.key.hashCode() else entry.hashCode()
        val occurrence = seen.getOrDefault(key, 0)
        seen[key] = occurrence + 1
        "turn:$key:$occurrence"
    }.asReversed()
}

private val turnDividerThickness = 1.dp
private val turnDividerBottom = 10.dp
private fun turnDividerTop(entry: ChatEntry) = if (entry is ChatEntry.Text) 6.dp else 0.dp

private fun ChatReply.headerCount(): Int = if (older != null || more) 1 else 0

@Composable
private fun OlderTurnsButton(loading: Boolean, failed: Boolean, colors: ActivityColors, onClick: () -> Unit, modifier: Modifier) {
    TextButton(onClick = onClick, enabled = !loading, modifier = modifier.fillMaxWidth()) {
        Text(when {
            loading -> "Loading..."
            failed -> "Cannot load older turns. Tap to retry."
            else -> "Show older turns"
        }, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp,
            color = if (failed && !loading) colors.error else colors.accent)
    }
}

/** The loading sign of a chat that shows nothing yet. A PC that answers soon gets none. */
@Composable
private fun LateLoading() {
    var late by remember { mutableStateOf(false) }
    LaunchedEffect(Unit) {
        delay(400)
        late = true
    }
    if (late) ActivityLoading()
}

/** The error banner of a failed read: first-load failure stays brief; refresh failures say the last turns stay and add the check hint. */
internal fun chatFailureNotice(state: ChatState): String? = when {
    !state.failed -> null
    state.reply == null -> CHAT_FAILED
    else -> "$CHAT_REFRESH_FAILED $CHAT_REFRESH_CHECK"
}

/**
 * The chats of [load] now and then every [periodMs] (read again after each chat) until the collection stops, as the screen shows
 * and leaves. [initial] keeps the turns of a read before a restarted poll (after a send), so a failed read there keeps them too.
 * `load` gets the ETag of the last 200 reply (null before one), and a 304 keeps it.
 */
internal fun chatPolls(initial: ChatState = ChatState(), periodMs: () -> Long = { CHAT_POLL_MS },
    load: suspend (String?) -> AsbApi.ChatResult): Flow<ChatState> = flow {
    var state = initial
    while (true) {
        state = chatStateAfter(state, load(state.etag))
        emit(state)
        delay(periodMs())
    }
}

/**
 * Whether the chat shows the Open on PC button: only for a not-live local row that the PC can open. A member row, any other
 * reason (`relay`, `unsupported`, or none from an older PC), a missing `canOpen`, and a live row show none.
 */
fun openOnPcOffered(row: Thread?): Boolean = row != null && row.canMessage == false &&
    row.messageReason == "not-live" && canOpenLocalChatOnPc(row)

/** The toolbar and a closed-session refusal offer Open on PC only for an openable local row. */
internal fun canOpenLocalChatOnPc(row: Thread?): Boolean = row != null && row.canOpen && !row.remote && !row.id.startsWith("m:")

/** True when the entry at [index] is a tool run immediately following an assistant text turn. */
internal fun isToolRunAfterAssistant(entries: List<ChatEntry>, index: Int): Boolean =
    index > 0 && entries[index] is ChatEntry.Tools && (entries[index - 1] as? ChatEntry.Text)?.turn?.role == "assistant"

/** True when the entry at [index] draws a leading divider above it. */
internal fun entryShowsLeadingDivider(entries: List<ChatEntry>, index: Int): Boolean =
    index > 0 && !isToolRunAfterAssistant(entries, index)

/** Start horizontal padding in dp for a tool run: 20 dp directly after an assistant turn, else 12 dp. */
internal fun toolRunStartPaddingDp(entries: List<ChatEntry>, index: Int): Int =
    TranscriptInset.value.toInt() + if (isToolRunAfterAssistant(entries, index)) 8 else 0

internal fun jumpToLatestVisible(hasTurns: Boolean, canScrollForward: Boolean, mentionShown: Boolean): Boolean =
    hasTurns && canScrollForward && !mentionShown

internal fun jumpToLatestLabel(hasNewReply: Boolean): String =
    if (hasNewReply) JUMP_TO_LATEST_NEW_REPLY else JUMP_TO_LATEST

/** The footer line when a row cannot take phone messages: read-only for non-openable `not-live` rows, else [messageReasonLine]. */
internal fun chatFooterLine(row: Thread, localMachine: String = ""): String? = when {
    row.canMessage != false -> null
    row.messageReason == "not-live" && !openOnPcOffered(row) -> {
        val name = chatMachineName(row, localMachine).ifEmpty { "the PC" }
        "Read-only on the phone. Open this session on $name to reply."
    }
    else -> messageReasonLine(row.messageReason)
}

/** The composer, the field, and the mention list after an edit of the field. */
internal data class ChatEdit(val composer: Composer, val field: TextFieldValue, val mention: Mention)

/** An edit of the field: the composer keeps the draft (Send reads it), and the field shows the draft that the limit leaves. */
internal fun chatEdit(composer: Composer, mention: Mention, value: TextFieldValue, sessions: List<Thread>): ChatEdit {
    val typed = if (value.text == composer.draft) composer else composer.type(value.text)
    val field = if (typed.draft == value.text) value else value.copy(text = typed.draft,
        selection = TextRange(value.selection.end.coerceAtMost(typed.draft.length)))
    return ChatEdit(typed, field, mentionAfterEdit(mention, typed.draft, minOf(value.selection.end, typed.draft.length), sessions))
}

/**
 * True when [turns] show that the not-confirmed attempt of [composer], started at [startMs], arrived: a phone turn at or after
 * the start with the same text. Only the Failed state (the one with Retry) resolves; Refused never does.
 */
internal fun chatShowsAttempt(composer: Composer, startMs: Long, turns: List<ChatTurn>): Boolean =
    composer.status == ComposerStatus.Failed && turns.any {
        it.atMs >= startMs && sentTurnText(it) == sameSpaces(composer.draft)
    }

/**
 * The text of a turn that a phone send can make, with runs of white space as one space, or null for other turns. The engine gives
 * a phone message either as a peer turn (`fromPhone`, in older records with a header line first) or, when it delivers it as native input, as a plain
 * `user` turn whose `Attached file:` lines come first.
 */
internal fun sentTurnText(turn: ChatTurn): String? = when {
    turn.fromPhone -> sameSpaces(phoneTurnText(turn.text))
    turn.role == "user" -> sameSpaces(turn.text.lines().dropWhile { it.startsWith("Attached file: ") }.joinToString("\n"))
    else -> null
}

private fun sameSpaces(text: String): String = text.trim().replace(Regex("\\s+"), " ")

/**
 * The phone turn that a send shows at once, until the chat has the real one. Its time is the newest turn time that the chat
 * showed at the send: the PC's own clock, so a wrong phone clock cannot break [chatShowsPending].
 */
internal fun pendingPhoneTurn(draft: String, files: List<ChatAttachment>, turns: List<ChatTurn>?): ChatTurn =
    ChatTurn("user", "", draft.trim(), turns?.maxOfOrNull { it.atMs } ?: Long.MIN_VALUE, false,
        attachments = files)

/**
 * True when [turn] is the real turn of [pending]: a phone or native user turn ([sentTurnText]) newer than the turns that the chat
 * showed at the send, with the same start of text. The engine cuts a turn at 2,000 characters and can add lines for files, so only
 * the first 200 are compared.
 */
internal fun chatShowsPending(pending: ChatTurn, turn: ChatTurn): Boolean = turn.atMs > pending.atMs &&
    sentTurnText(turn)?.contains(sentTurnText(pending).orEmpty().take(200)) == true

/** A poll that only drops old turns, adds owner turns, or changes tools is not a new reply. */
internal fun hasNewChatReply(previous: List<ChatTurn>?, turns: List<ChatTurn>): Boolean {
    val old = previous.orEmpty().groupingBy { it }.eachCount().toMutableMap()
    return turns.any { turn ->
        if (turn.fromPhone || (turn.role != "assistant" && turn.role != "peer")) return@any false
        val count = old[turn] ?: return@any true
        if (count == 1) old.remove(turn) else old[turn] = count - 1
        false
    }
}

/**
 * The chat view of a Claude Desktop Code session: turns oldest first, a poll every [CHAT_POLL_MS] while the screen shows (every
 * [CHAT_POLL_FAST_MS] while the session works or a sent text is not in the chat yet), and the text in memory only (no saved
 * state, no file, no log). [row] is the dashboard row of the session, which offers the
 * composer while its `canMessage` is true; a null row (the row left the board) shows no composer. [sessions] is the dashboard's
 * session list, which gives the `@` mention list its rows. A new [requestTapMs], the time of a notification tap, brings an open chat
 * to its request card.
 */
@Composable
fun ChatScreen(api: AsbApi, engine: String, id: String, row: Thread?, sessions: List<Thread>, onBack: () -> Unit,
    clock: () -> Long = System::currentTimeMillis,
    pickAttachments: ((AttachmentKind, (List<PickedAttachment>) -> Unit) -> Unit)? = null,
    requestModel: SessionsViewModel? = null, offline: Boolean = false, requestTapMs: Long = 0L) {
    val colors = activityColors()
    val context = LocalContext.current
    // The paired PC's name, as the list banner names it; a member engine's own name comes first.
    val serverName = remember(context) { Store(context).serverName }
    var machineName by remember(engine, serverName) { mutableStateOf(serverName) }
    val scope = rememberCoroutineScope()
    // The message, its files, and its send stay over Back and a rotation, and so do the last turns.
    val chats = requestModel?.chats ?: remember { ChatMemory(CoroutineScope(scope.coroutineContext + SupervisorJob())) }
    val lastRead = remember(id, engine) { chats.lastRead(engine, id) }
    var state by remember(id, engine) { mutableStateOf(lastRead?.state ?: ChatState()) }
    var history by remember(id, engine) { mutableStateOf(lastRead?.history ?: ChatHistory()) }
    val fromMemory = !lastRead?.state?.reply?.turns.isNullOrEmpty()
    var loadingOlder by remember(id, engine) { mutableStateOf(false) }
    var failedOlder by remember(id, engine) { mutableStateOf(false) }
    var chatTools by remember(id, engine) { mutableStateOf(false) }
    // The Open on PC button: its run, the line under it, and the `Opened on` name after a run succeeds.
    var opening by remember(id) { mutableStateOf(false) }
    var openNote by remember(id) { mutableStateOf("") }
    val draft = remember(id) { chats.draft(id) }
    DisposableEffect(draft) {
        draft.screens++
        onDispose {
            draft.screens--
            chats.tidy(id)
        }
    }
    var composer by draft::composer
    var field by draft::field
    var mention by draft::mention
    // The tool runs that the user opened, keyed by the `atMs` of their first item; leaving the screen forgets them.
    var openRuns by remember(id) { mutableStateOf(emptySet<Long>()) }
    // Expanded long code blocks while this chat stays open; leaving the screen forgets them.
    var expandedCodeBlocks by remember(id) { mutableStateOf(emptySet<String>()) }
    var filesAvailable by remember(id) { mutableStateOf(false) }
    // A row that starts to take files while the chat is open reads hello once more.
    val takesFiles = row?.canMessage == true && row.canAttach
    var helloRead by remember(id, engine, takesFiles) { mutableStateOf(false) }
    val dismissMention = { mention = Mention(pickedToken = mention.pickedToken) }
    val pending = draft.pending
    val list = rememberSaveable(id, engine, saver = AwayFromTheEnd) { LazyListState(PAST_THE_LAST_ITEM) }
    var fingerDown by remember(list) { mutableStateOf(false) }
    var armEpoch by remember(list) { mutableIntStateOf(0) }
    val kept = remember(id, engine) { ChatRequests() }
    val approval = row?.approval ?: kept.approval
    val question = row?.question ?: kept.question
    val approvalDraft = remember(id, engine, approval?.requestId) { approval?.let { mutableStateOf(ApprovalCard(it)) } }
    val questionDraft = remember(id, engine, question?.requestId) { question?.let { mutableStateOf(QuestionCard(it)) } }
    val approvalAnnounced = remember(approvalDraft) { mutableStateOf(false) }
    val questionAnnounced = remember(questionDraft) { mutableStateOf(false) }
    var nextStepAfter by remember(questionDraft) { mutableLongStateOf(Long.MAX_VALUE) }
    var nextStepDelivered by remember(questionDraft) { mutableStateOf(false) }
    val phoneAnswerShown = nextStepDelivered || (question?.kind == "next-step" && questionDraft?.value?.status == CardStatus.Sent &&
        state.reply?.turns.orEmpty().any { it.isNextStepAnswer(question, nextStepAfter) })
    val approvalKey = approval?.let { "approval:${it.requestId}" }.takeIf { requestModel != null }
    val questionKey = question?.let { "question:${it.requestId}" }.takeIf { requestModel != null && !phoneAnswerShown }
    val requestKeys = listOfNotNull(approvalKey, questionKey)
    val liveRequestKeys = listOfNotNull(approvalKey.takeIf { row?.approval != null }, questionKey.takeIf { row?.question != null })
    val latestRequestKeys by rememberUpdatedState(requestKeys)
    val active = remember(kept) { mutableStateOf(false) }
    DisposableEffect(kept) {
        active.value = true
        onDispose { active.value = false }
    }
    val newRequests = liveRequestKeys.filterNot { it in kept.liveKeys }
    // The scrolls to new text that move, or that wait for its layout. The reader counts as at the end meanwhile.
    var glides by remember(list) { mutableIntStateOf(0) }
    val reducedMotion by rememberUpdatedState(rememberReducedMotion())
    // Read the previous list layout before the new items make it scrollable.
    val followArrival = !fingerDown && (glides > 0 || (!list.canScrollForward && !list.isScrollInProgress))
    SideEffect {
        if (phoneAnswerShown) nextStepDelivered = true
        kept.liveKeys = liveRequestKeys
        kept.approval = row?.approval ?: kept.approval
        kept.question = row?.question ?: kept.question
    }
    val listTouch = Modifier.pointerInput(list) {
        awaitEachGesture {
            awaitFirstDown(requireUnconsumed = false, pass = PointerEventPass.Initial)
            fingerDown = true
            try {
                do { val event = awaitPointerEvent(PointerEventPass.Initial) } while (event.changes.any { it.pressed })
            } finally { fingerDown = false }
        }
    }
    // Text glides in. A request card is there at once, because its buttons must not move under a finger.
    suspend fun scrollToLatest(requestKey: String? = latestRequestKeys.firstOrNull(), glide: Boolean = true) {
        val keys = latestRequestKeys
        val count = list.layoutInfo.totalItemsCount
        if (count == 0) return
        val requestIndex = keys.indexOf(requestKey)
        if (requestIndex >= 0 && count >= keys.size) {
            armEpoch++
            list.scrollToItem(count - keys.size + requestIndex)
        } else if (glide && !reducedMotion) {
            glides++
            try { glideToEnd(list) } finally { glides-- }
        } else scrollToEnd(list)
    }
    // Follows new text after its layout. False when a finger or a fling holds the list. A finger can also end the glide, which cancels
    // the caller: run it in a coroutine of its own.
    suspend fun followText(): Boolean {
        glides++
        try {
            repeat(2) { withFrameNanos {} }
            if (fingerDown || (list.isScrollInProgress && glides == 1)) return false
            scrollToLatest()
            return true
        } finally { glides-- }
    }
    var composerHeight by remember(list, row?.canMessage) { mutableIntStateOf(0) }
    // Measure against the inset applied in composition, not the next animation frame from onSizeChanged.
    val appliedHeight by rememberUpdatedState(composerHeight)
    val keepEndOnResize = remember(list) {
        var height = 0
        Modifier.layout { measurable, constraints ->
            val newHeight = constraints.maxHeight - appliedHeight
            if (height > 0 && newHeight != height && latestRequestKeys.isNotEmpty()) armEpoch++
            // Read the old scroll state before the smaller viewport makes more content scrollable.
            if (height > 0 && newHeight < height && !list.canScrollForward && !fingerDown && latestRequestKeys.isEmpty()) {
                list.layoutInfo.visibleItemsInfo.lastOrNull()?.let { list.requestScrollToItem(it.index, it.size) }
            }
            height = newHeight
            val child = measurable.measure(constraints)
            layout(child.width, child.height) { child.placeRelative(0, 0) }
        }
    }
    val showJumpToLatest by remember(list) { derivedStateOf { list.canScrollForward } }
    var hasNewReply by remember(id) { mutableStateOf(false) }
    LaunchedEffect(showJumpToLatest) { if (!showJumpToLatest) hasNewReply = false }
    var jumpRequest by remember(kept) { mutableStateOf<String?>(null) }
    LaunchedEffect(liveRequestKeys) {
        if (newRequests.isEmpty()) return@LaunchedEffect
        val target = newRequests.first()
        repeat(2) { withFrameNanos {} }
        if (followArrival && !fingerDown && (glides > 0 || !list.isScrollInProgress)) scrollToLatest(target)
        else if (list.canScrollForward) {
            jumpRequest = target
            hasNewReply = true
        }
    }
    LaunchedEffect(requestTapMs) {
        if (requestTapMs == 0L || requestKeys.isEmpty()) return@LaunchedEffect
        repeat(2) { withFrameNanos {} }
        scrollToLatest()
    }
    // A reader at the end sees the sent text at once; a reader higher up stays where they are (the jump after Sent is below).
    LaunchedEffect(pending.lastOrNull()) {
        if (pending.isNotEmpty() && followArrival) scope.launch { followText() }
    }
    val runOpenOnPc: () -> Unit = {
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
    }
    // The transcript of the first reply fades in, once. Text from the memory, a sent turn, and a request card are there at once.
    val transcriptAlpha = remember(list) { Animatable(if (fromMemory) 1f else 0f) }
    LaunchedEffect(transcriptAlpha, state.reply != null, pending.isNotEmpty()) {
        // The real turn takes the place of a sent turn that shows already, so it must not fade in again.
        if (pending.isNotEmpty()) transcriptAlpha.snapTo(1f)
        else if (state.reply != null) transcriptAlpha.animateTo(1f, EnterFade)
    }
    val transcriptFades by remember(transcriptAlpha) { derivedStateOf { transcriptAlpha.value < 1f } }
    val fadeIn = if (transcriptFades && !reducedMotion) Modifier.graphicsLayer { alpha = transcriptAlpha.value } else Modifier
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    // The first reply opens at its newest turn; later polls follow only while the reader is at the end. Turns from the memory open
    // the chat without a reply, so the first reply does not pull a reader who scrolled up.
    var opened by remember(list) { mutableStateOf(fromMemory && list.firstVisibleItemIndex != PAST_THE_LAST_ITEM) }
    LaunchedEffect(list) {
        if (!fromMemory || opened) return@LaunchedEffect
        repeat(2) { withFrameNanos {} }
        if (!opened && !fingerDown && !list.isScrollInProgress) scrollToLatest(glide = false)
        opened = true
    }
    // The first good read of this visit. A chat from the memory shows its request before the turns that came since the last visit.
    var caughtUp by remember(list) { mutableStateOf(false) }
    val latest = rememberUpdatedState(state)
    val working = row?.state == "working"
    val workingNow = rememberUpdatedState(working)
    LaunchedEffect(engine) {
        api.engineName(engine)?.takeIf { it.isNotBlank() }?.let { machineName = it }
    }
    BackHandler(enabled = mention.shown) { dismissMention() }
    BackHandler(enabled = !mention.shown, onBack = onBack)
    // A send-only row (an agy session) reads no chat: no /chat request, and the note above the composer explains it.
    val readable = chatReadable(row)
    // Without it a sent text has no turn on the screen, so it stays in the field until the PC answers.
    val showsTurns = readable && !state.off && !state.none
    // A send restarts the poll: once at once, and once more after 2 s.
    LaunchedEffect(api, engine, id, lifecycle, draft.readKey, readable, takesFiles) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            if (!helloRead) {
                // One hello for both flags; an older PC keeps both false. The first read of the screen can use the hello that the
                // list read last, so the first paint needs one round trip. That hello can be older than the row: a row that takes
                // files needs a new one if it has no `files`. After a failed hello, the next start of this effect tries again.
                val known = api.knownHello(engine)
                val fresh = if (known != null && (known.files || !takesFiles)) null
                    else try { api.hello(engine) } catch (_: AsbError) { null }
                val hello = fresh ?: known
                filesAvailable = hello?.files ?: false
                chatTools = hello?.chatTools ?: false
                helloRead = fresh != null || known?.files == true
            }
            val tools = chatTools
            if (!readable) return@repeatOnLifecycle
            var previousReply = latest.value.reply
            var previousTurns = latest.value.reply?.turns
            val period = { chatPollPeriodMs(workingNow.value, draft.pending.isNotEmpty()) }
            chatPolls(latest.value, period) { etag -> api.chat(id, engine, tools = tools, etag = etag) }.collect { next ->
                val wasAtEnd = !list.canScrollForward || glides > 0
                val firstRead = !caughtUp && !next.failed
                if (firstRead) caughtUp = true
                val changed = next.reply != previousReply
                if (next.reply == null) history = ChatHistory()
                else if (changed) history = history.refresh(previousReply, next.reply)
                previousReply = next.reply
                state = next
                chats.keep(engine, id, next, history)
                val turns = next.reply?.turns
                turns?.let(draft::showsTurns)
                if (turns != null && turns.isNotEmpty()) {
                    val isNew = changed && hasNewChatReply(previousTurns, turns)
                    val sendToFollow = draft.followSendId
                    if (!opened) {
                        repeat(2) { withFrameNanos {} }
                        if (!fingerDown && !list.isScrollInProgress) {
                            scrollToLatest(glide = false)
                            // A poll restart can cancel the scroll. Keep the request until the scroll finishes.
                            opened = true
                            if (draft.followSendId == sendToFollow) draft.followSendId = null
                        } else if (isNew) hasNewReply = true
                    } else if (sendToFollow != null || (wasAtEnd && changed && (firstRead || latestRequestKeys.isEmpty()))) {
                        draft.followSendId = null
                        // Not in the poll: a finger that ends the glide must not end the poll.
                        scope.launch {
                            if (followText()) return@launch
                            if (draft.followSendId == null) draft.followSendId = sendToFollow
                            if (isNew) hasNewReply = true
                        }
                    } else if (!wasAtEnd && isNew) hasNewReply = true
                }
                if (next.reply != null) previousTurns = turns
            }
        }
    }
    LaunchedEffect(draft, lifecycle) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            while (true) {
                draft.noteOldAttempts(clock())
                delay(60_000)
            }
        }
    }
    val density = LocalDensity.current
    val loadOlder: () -> Unit = {
        val requested = state.reply
        // A poll during the load moves turns into the history, so the older page goes to the history of its request.
        val base = history
        val before = requested?.let(base::shown)?.older
        if (before != null && !loadingOlder) {
            loadingOlder = true
            scope.launch {
                try {
                    val result = api.chat(id, engine, tools = chatTools, before = before)
                    val newest = state.reply
                    if (newest != null && result is AsbApi.ChatResult.Shown) {
                        val old = history.shown(newest)
                        val anchor = list.layoutInfo.visibleItemsInfo.firstOrNull { it.index >= old.headerCount() }
                        history = base.prepend(result.reply, requested).refresh(requested, newest)
                        chats.keep(engine, id, state, history)
                        val shown = history.shown(newest)
                        if (anchor != null) {
                            val beforeEntries = chatEntries(old.turns)
                            val afterEntries = chatEntries(shown.turns)
                            val index = chatEntryKeys(afterEntries).indexOfFirst { it == anchor.key }
                            if (index >= 0) {
                                val formerIndex = anchor.index - old.headerCount()
                                val hadDivider = formerIndex in beforeEntries.indices && entryShowsLeadingDivider(beforeEntries, formerIndex)
                                val hasDivider = entryShowsLeadingDivider(afterEntries, index)
                                val divider = with(density) {
                                    turnDividerTop(afterEntries[index]).roundToPx() + turnDividerBottom.roundToPx() + turnDividerThickness.roundToPx()
                                }
                                val shift = if (hadDivider == hasDivider) 0 else if (hasDivider) divider else -divider
                                list.requestScrollToItem(index + shown.headerCount(), shift - anchor.offset)
                            }
                        }
                        failedOlder = false
                    } else failedOlder = true
                } finally {
                    loadingOlder = false
                }
            }
        }
    }
    // The names and sizes are read off the main thread: a provider of cloud files can block there.
    val addPicked: (List<Uri>) -> Unit = { uris ->
        // The files stay longer than this screen, so they hold the application and not the activity.
        if (uris.isNotEmpty()) chats.scope.launch {
            val picked = resolvePickedUris(context.applicationContext, uris)
            // Asked for again: a chat that closed meanwhile dropped its empty draft.
            chats.draft(id).attach(api, engine, picked, clock)
        }
    }
    // System photo picker (images) and document picker (other types): no storage permission, no camera in v1.
    val photoPicker = rememberLauncherForActivityResult(
        ActivityResultContracts.PickMultipleVisualMedia(MAX_ATTACHMENT_COUNT), addPicked)
    val filePicker = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments(), addPicked)
    val onAttach: (AttachmentKind) -> Unit = { kind ->
        if (composer.attachments.size >= MAX_ATTACHMENT_COUNT) {
            composer = composer.copy(attachNote = ATTACH_LIMIT_LINE)
        } else if (pickAttachments != null) {
            pickAttachments(kind) { picked -> draft.attach(api, engine, picked, clock) }
        } else {
            when (kind) {
                AttachmentKind.Photo -> photoPicker.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly))
                AttachmentKind.File -> filePicker.launch(arrayOf("*/*"))
            }
        }
    }
    // The keyboard comes in with imePadding below, which reads it in layout, not in the composition of the Scaffold body.
    Scaffold(contentWindowInsets = SafeContentInsetsNoIme, topBar = {
        ChatTopBar(
            title = chatBarTitle(row),
            subtitle = chatBarSubtitle(row, machineName),
            subtitleSpeech = chatBarSubtitleSpeech(row, machineName),
            backDescription = "Back",
            onOpenOnPc = runOpenOnPc.takeIf { canOpenLocalChatOnPc(row) },
            openingOnPc = opening,
            onBack = {
                when {
                    mention.shown -> dismissMention()
                    else -> onBack()
                }
            },
        )
    }) { padding ->
        Column(Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding).imePadding().background(colors.background)
            .semantics { isTraversalGroup = true }) {
            val failureNotice = if (showsTurns) chatFailureNotice(state) else null
            val notice = when {
                // A send-only row (an agy session) has no chat to read: it says so once.
                !readable -> SEND_ONLY_NOTE
                state.off -> CHAT_OFF
                state.none -> CHAT_NONE
                else -> failureNotice
            }
            notice?.let {
                Text(it, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp,
                    color = if (failureNotice != null && it == failureNotice) colors.error else colors.muted,
                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 16.dp)
                        .semantics { liveRegion = LiveRegionMode.Polite })
            }
            // Remembered: after Show older turns, shown() would give a new reply at each recomposition and break the lazy list lambda.
            val reply = remember(state, history, showsTurns) {
                state.reply?.takeIf { showsTurns }?.let(history::shown)
            }
            val notes = undeliveredNotes(row)
            if (notes.isNotEmpty() && requestKeys.isEmpty()) {
                Column(Modifier.weight(1f, fill = false).fillMaxWidth()
                    .verticalScroll(rememberScrollState(), reverseScrolling = true).padding(horizontal = 16.dp, vertical = 8.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    for (note in notes) Text(note, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp, color = colors.muted)
                }
            }
            val shownPending = if (showsTurns) pending else emptyList()
            val hasList = reply != null || requestKeys.isNotEmpty() || shownPending.isNotEmpty()
            val canMessage = row?.canMessage
            val messageLimit = phoneMessageLimit(row?.provider)
            val composerInset = with(density) { composerHeight.toDp() }
            Box(if (hasList || readable) Modifier.weight(1f).fillMaxWidth() else Modifier.fillMaxWidth()) {
                if (hasList) {
                    if (reply != null && reply.turns.isEmpty() && requestKeys.isEmpty() && shownPending.isEmpty()) {
                        Text(CHAT_EMPTY, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp, color = colors.muted,
                            modifier = Modifier.padding(16.dp))
                    } else {
                        val entries = remember(reply?.turns, shownPending) { chatEntries(reply?.turns.orEmpty() + shownPending) }
                        val keys = remember(entries) { chatEntryKeys(entries) }
                        SelectionContainer(Modifier.fillMaxSize()) {
                            LazyColumn(state = list, modifier = Modifier.fillMaxSize().then(keepEndOnResize).then(listTouch),
                                contentPadding = PaddingValues(top = 16.dp, bottom = 16.dp + composerInset),
                                verticalArrangement = Arrangement.spacedBy(10.dp)) {
                                if (reply?.older != null) item(key = "more") {
                                    OlderTurnsButton(loadingOlder, failedOlder, colors, loadOlder, fadeIn)
                                } else if (reply?.more == true) item(key = "more") {
                                    Text(CHAT_OLDER, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp, color = colors.muted,
                                        modifier = fadeIn.fillMaxWidth().padding(horizontal = TranscriptInset),
                                        textAlign = TextAlign.Center)
                                }
                                itemsIndexed(entries, key = { index, _ -> keys[index] },
                                    contentType = { _, entry -> entry is ChatEntry.Tools }) { index, entry ->
                                    if (entryShowsLeadingDivider(entries, index)) HorizontalDivider(
                                        fadeIn.padding(start = TranscriptInset, end = TranscriptInset,
                                            top = turnDividerTop(entry), bottom = turnDividerBottom),
                                        thickness = turnDividerThickness, color = colors.divider)
                                    when (entry) {
                                        is ChatEntry.Text -> ChatTurnRow(
                                            entry.turn,
                                            colors,
                                            provider = row?.provider.orEmpty(),
                                            expandedCodeBlocks = expandedCodeBlocks,
                                            onToggleCodeBlock = { key ->
                                                expandedCodeBlocks = if (key in expandedCodeBlocks) expandedCodeBlocks - key else expandedCodeBlocks + key
                                            },
                                            keyPrefix = keys[index],
                                            modifier = if (entry.turn in shownPending) Modifier.appearOnce() else fadeIn,
                                        )
                                        is ChatEntry.Tools -> Box(fadeIn.padding(start = toolRunStartPaddingDp(entries, index).dp, end = TranscriptInset)) {
                                            ChatToolRun(entry, entry.key in openRuns, onToggle = {
                                                openRuns = if (entry.key in openRuns) openRuns - entry.key else openRuns + entry.key
                                            }, colors = colors, stale = state.failed)
                                        }
                                    }
                                }
                                // Send-only notes stay above the composer, before any requests.
                                if (notes.isNotEmpty()) item(key = "undelivered") {
                                    Column(Modifier.padding(horizontal = 16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                                        for (note in notes) Text(note, fontSize = 12.sp, lineHeight = 18.sp,
                                            letterSpacing = 0.sp, color = colors.muted)
                                    }
                                }
                                if (approvalKey != null && approval != null && requestModel != null) item(approvalKey) {
                                    DisableSelection {
                                        Box(Modifier.padding(horizontal = TranscriptInset)) {
                                            ApprovalCardPanel(id, approval, row?.approval == null, offline, requestModel,
                                                colors.text, colors.muted, colors.track, approvalDraft,
                                                showResultOnCard = { active.value && approvalKey in latestRequestKeys },
                                                announced = approvalAnnounced, armEpoch = armEpoch, onDone = {})
                                        }
                                    }
                                }
                                if (questionKey != null && question != null && requestModel != null) item(questionKey) {
                                    DisableSelection {
                                        Box(Modifier.padding(horizontal = TranscriptInset)) {
                                            QuestionCardPanel(id, question, row?.question == null, offline, requestModel,
                                                colors.text, colors.muted, colors.track, questionDraft,
                                                showResultOnCard = { active.value && questionKey in latestRequestKeys },
                                                announced = questionAnnounced, onDone = {},
                                                onPost = { nextStepAfter = state.reply?.turns?.maxOfOrNull { it.atMs } ?: Long.MIN_VALUE })
                                        }
                                    }
                                }
                            }
                        }
                    }
                    // An overlay on the list: only the arrow covers the transcript, not a full-width band.
                    JumpToLatestArrow(
                        visible = jumpToLatestVisible(!reply?.turns.isNullOrEmpty() || shownPending.isNotEmpty() || requestKeys.isNotEmpty(), showJumpToLatest && glides == 0,
                            mention.shown),
                        hasNewReply = hasNewReply, colors = colors,
                        onClick = {
                            scope.launch {
                                scrollToLatest(jumpRequest?.takeIf { it in requestKeys } ?: requestKeys.firstOrNull())
                                jumpRequest = null
                                hasNewReply = false
                            }
                        },
                        modifier = Modifier.align(Alignment.BottomEnd).padding(bottom = composerInset),
                    )
                }
                if (!hasList && readable && notice == null) LateLoading()
                if (canMessage == true) MessageComposer(composer, working, field, mention,
                    modifier = Modifier.align(Alignment.BottomCenter).onSizeChanged { composerHeight = it.height }
                        .semantics { isTraversalGroup = true; traversalIndex = 1f },
                    limit = messageLimit, atPrompt = !readable,
                    messageLabel = if (row.question != null && questionKey != null) "Message (not the answer)" else "Message",
                    cannotReachPc = failureNotice != null && reply != null, onDismissMention = dismissMention,
                    attach = filesAvailable && row.canAttach, onAttach = onAttach,
                    onRemoveAttachment = draft::removeAttachment,
                    showRefusalOpen = canOpenLocalChatOnPc(row), openingOnPc = opening, openOnPcNote = openNote, onOpenOnPc = runOpenOnPc,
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
                    if (composer.canSend(messageLimit)) {
                        openNote = ""
                        draft.send(api, engine, composer, showsTurns, state.reply?.turns, clock)
                    }
                }, sending = draft.sends, unsent = draft.unsent, onRemoveUnsent = draft::removeUnsent,
                    onRetryUnsent = { draft.send(api, engine, it, showsTurns, state.reply?.turns, clock) })
            }
            // An older PC sends no canMessage field: no composer and no line.
            if (canMessage == false) {
                chatFooterLine(row, machineName)?.let {
                    Text(it, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp, color = colors.muted,
                        modifier = Modifier.padding(horizontal = 16.dp, vertical = 16.dp)
                            .semantics { liveRegion = LiveRegionMode.Polite })
                }
                if (openOnPcOffered(row)) {
                    Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp).padding(bottom = 16.dp),
                        verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        Button(onClick = runOpenOnPc, enabled = !opening, shape = MaterialTheme.shapes.small,
                            modifier = Modifier.heightIn(min = 48.dp)) {
                            Text(if (opening) OPENING else OPEN_ON_PC, fontSize = 13.sp, fontWeight = FontWeight.Bold)
                        }
                    }
                }
            }
            if (canMessage != true && openNote.isNotEmpty()) {
                Text(openNote, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp, color = colors.muted,
                    modifier = Modifier.padding(horizontal = 16.dp).padding(bottom = 16.dp)
                        .semantics { liveRegion = LiveRegionMode.Polite })
            }
        }
    }
}

// Last live payloads and arrival IDs. The drafts are separate state cells keyed by request ID above the lazy list.
private class ChatRequests {
    var approval: PhoneApproval? = null
    var question: PhoneQuestion? = null
    var liveKeys: List<String> = emptyList()
}

private fun ChatTurn.isNextStepAnswer(question: PhoneQuestion, after: Long): Boolean {
    if (!fromPhone || atMs <= after) return false
    val ask = question.questions.firstOrNull()?.question?.replace('\n', ' ')?.replace('\t', ' ')?.trim() ?: return false
    val head = ask.take(ask.offsetByCodePoints(0, minOf(200, ask.codePointCount(0, ask.length))))
    return text.substringBefore('\n').endsWith(" through ASB. It answers your question: \"$head\"]")
}

private suspend fun scrollToEnd(list: LazyListState) {
    list.scrollToItem(list.layoutInfo.totalItemsCount - 1)
    if (list.canScrollForward) list.scrollBy(1_000_000f)
}

/** Moves to the end in 200 ms. Only the last screen of the way moves; a longer way first jumps to there. */
internal suspend fun glideToEnd(list: LazyListState) {
    val screen = list.layoutInfo.viewportSize.height.toFloat()
    // The list knows no size of an item that it has not laid out yet, so measure the way: go there and back in the same frame.
    val rest = list.scrollBy(screen)
    if (rest == 0f) return
    if (list.canScrollForward) scrollToEnd(list)
    list.scrollBy(-rest)
    list.animateScrollBy(rest, tween(200))
    // The text or the composer can grow during the glide.
    if (list.canScrollForward) scrollToEnd(list)
}

/** The text of a turn that the owner sent: without the `[Sent from the owner's phone ...]` first line that older records have. */
internal fun phoneTurnText(text: String): String =
    if (text.startsWith("[Sent from the owner's phone")) text.substringAfter("\n", "") else text

/** The label above a turn: `You` for the owner (also for a phone send), `Peer · <name>`, or the session's app. */
internal fun chatTurnLabel(turn: ChatTurn, provider: String = ""): String = when {
    turn.fromPhone -> "You"
    turn.role == "peer" -> if (turn.name.isBlank()) "Peer" else "Peer · ${turn.name}"
    turn.role == "assistant" -> when (provider) {
        "codex" -> "Codex"
        "opencode" -> "OpenCode"
        "antigravity" -> "Antigravity"
        "pi" -> "Pi"
        "mcode" -> "MiniMax Code"
        "claude-desktop-code", "claude-code", "claude" -> "Claude"
        else -> "Assistant"
    }
    else -> "You"
}

/** The owner's own labels take the accent color; a peer and the assistant take the muted one. */
internal fun chatTurnLabelIsYours(turn: ChatTurn): Boolean = turn.fromPhone || turn.role == "user"

/** Non-phone peer turns use a semibold muted label to tell them from the assistant without the owner accent rule. */
internal fun chatTurnLabelIsPeer(turn: ChatTurn): Boolean = !turn.fromPhone && turn.role == "peer"

/** The title of the chat top bar: the row title on up to two lines, or [CHAT_TITLE] when the row is gone or its title is blank. */
internal fun chatBarTitle(row: Thread?): String =
    row?.title?.replace(WHITESPACE, " ")?.trim()?.ifEmpty { null } ?: CHAT_TITLE

private fun chatMachineName(row: Thread, localMachine: String): String =
    (if (row.remote) row.machineName else localMachine).trim()

private fun chatBarWhere(row: Thread, localMachine: String): List<String> = if (row.remote) {
    listOf(chatMachineName(row, localMachine).ifEmpty { "another machine" })
} else {
    listOfNotNull(
        chatMachineName(row, localMachine).ifEmpty { null },
        "CLI".takeIf { row.surface == "cli" || row.inTerminal },
    )
}

/**
 * The machine and surface after the title (the member's machine, or the paired PC name and `CLI` when local),
 * then ` · ` and the model label when there is one.
 */
internal fun chatBarSubtitle(row: Thread?, localMachine: String = ""): String {
    if (row == null) return ""
    return (chatBarWhere(row, localMachine) + listOfNotNull(modelLabel(row.model, row.effort).ifEmpty { null }))
        .joinToString(" · ")
}

/** The same subtitle for TalkBack: the machine and surface, then `Model <name>, effort <effort>` when the row holds one. */
internal fun chatBarSubtitleSpeech(row: Thread?, localMachine: String = ""): String {
    if (row == null) return ""
    return (chatBarWhere(row, localMachine) + listOfNotNull(modelSpoken(row.model, row.effort).ifEmpty { null }))
        .joinToString(", ")
}

private val WHITESPACE = Regex("""[\u0009-\u000D\u001C-\u0020\u0085\u00A0\u1680\u2000-\u200A\u2028\u2029\u202F\u205F\u3000]+""")

/**
 * The round arrow that jumps to the latest turn. It fades in with a small scale and fades out, so the frames in which a new item is
 * there and the scroll to it has not run yet show no flash. It is a function of its own: inside the chat Column an AnimatedVisibility
 * call resolves to the ColumnScope overload, which the nested Box scope may not call.
 */
@Composable
internal fun JumpToLatestArrow(visible: Boolean, hasNewReply: Boolean, colors: ActivityColors, onClick: () -> Unit,
    modifier: Modifier) {
    AnimatedVisibility(visible, modifier, enter = if (hasNewReply) EnterTransition.None else fadeIn(EnterFade),
        exit = fadeOut(ExitFade)) {
        Box(Modifier.padding(horizontal = TranscriptInset, vertical = 4.dp)) {
            OutlinedIconButton(
                onClick = onClick,
                shape = CircleShape,
                colors = IconButtonDefaults.outlinedIconButtonColors(
                    containerColor = colors.background,
                    contentColor = colors.accent,
                ),
                border = BorderStroke(1.dp, colors.edge),
                modifier = Modifier.size(48.dp)
                    .then(if (hasNewReply) Modifier.semantics { liveRegion = LiveRegionMode.Polite } else Modifier),
            ) {
                Icon(Icons.Default.KeyboardArrowDown, contentDescription = jumpToLatestLabel(hasNewReply),
                    modifier = Modifier.size(28.dp))
            }
            // The new-reply dot on the circle's top-end edge: 10 dp of accent in a 2 dp ring of the background.
            if (hasNewReply) Box(Modifier.align(Alignment.TopEnd).size(14.dp).background(colors.background, CircleShape)
                .padding(2.dp).background(colors.accent, CircleShape))
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ChatTopBar(
    title: String,
    subtitle: String,
    subtitleSpeech: String,
    backDescription: String,
    onOpenOnPc: (() -> Unit)?,
    openingOnPc: Boolean,
    onBack: () -> Unit,
) {
    val colors = activityColors()
    Surface(color = colors.background, contentColor = colors.text, modifier = Modifier.semantics {
        isTraversalGroup = true
        traversalIndex = -1f
    }) {
        Column(Modifier.fillMaxWidth()) {
            Row(
                Modifier.fillMaxWidth().windowInsetsPadding(SafeTopBarInsets).heightIn(min = 64.dp)
                    .padding(horizontal = 4.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                IconButton(onClick = onBack, modifier = Modifier.semantics { traversalIndex = -1f }) {
                    Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = backDescription, tint = colors.text)
                }
                Column(Modifier.weight(1f).padding(horizontal = 4.dp)) {
                    Text(title, fontSize = 18.sp, lineHeight = 22.sp, maxLines = 2,
                        overflow = TextOverflow.Ellipsis, color = colors.text)
                    if (subtitle.isNotEmpty()) Text(subtitle, fontSize = 12.sp, color = colors.muted, maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        // TalkBack reads the words above; the text stays for tests and selection.
                        modifier = if (subtitleSpeech == subtitle) Modifier else Modifier.semantics {
                            contentDescription = subtitleSpeech
                        })
                }
                if (onOpenOnPc != null) {
                    TooltipBox(
                        positionProvider = TooltipDefaults.rememberTooltipPositionProvider(TooltipAnchorPosition.Above),
                        tooltip = { PlainTooltip { Text(OPEN_ON_PC) } },
                        state = rememberTooltipState(),
                    ) {
                        IconButton(onClick = onOpenOnPc, enabled = !openingOnPc,
                            modifier = Modifier.size(48.dp).semantics { traversalIndex = 1f }) {
                            Icon(OpenOnPcIcon, contentDescription = OPEN_ON_PC,
                                tint = if (openingOnPc) colors.muted else colors.text)
                        }
                    }
                }
            }
            HorizontalDivider(thickness = 1.dp, color = colors.divider)
        }
    }
}

// The Open on PC glyph: a monitor outline (screen and stand), 1.8 wide with round caps like FiltersIcon.
private val OpenOnPcIcon = ImageVector.Builder("OpenOnPc", 24.dp, 24.dp, 24f, 24f).apply {
    path(stroke = SolidColor(Color.Black), strokeLineWidth = 1.8f, strokeLineCap = StrokeCap.Round,
        strokeLineJoin = StrokeJoin.Round) {
        moveTo(3f, 4f)
        horizontalLineTo(21f)
        verticalLineTo(16f)
        horizontalLineTo(3f)
        close()
        moveTo(12f, 16f)
        verticalLineTo(20f)
        moveTo(8f, 20f)
        horizontalLineTo(16f)
    }
}.build()

/** The turn of a send that shows at once: it fades in and rises 12 dp, once. The system animator scale applies to it. */
@Composable
internal fun Modifier.appearOnce(): Modifier {
    val reduced = rememberReducedMotion()
    val shown = remember { Animatable(if (reduced) 1f else 0f) }
    LaunchedEffect(reduced) {
        if (reduced) shown.snapTo(1f) else shown.animateTo(1f, tween(180, easing = FastOutSlowInEasing))
    }
    return graphicsLayer { alpha = .7f + .3f * shown.value; translationY = (1f - shown.value) * 12.dp.toPx() }
}

/**
 * One turn, full width: the label line, then the Markdown body. Owner turns carry a 2 dp accent rule in the leading gutter.
 * A turn that the owner sent from the phone shows as `You`, with its text without the first line. The engine text of a
 * cut turn ends with … itself, and [CHAT_TURN_CUT] follows it.
 */
@Composable
private fun ChatTurnRow(
    turn: ChatTurn,
    colors: ActivityColors,
    modifier: Modifier = Modifier,
    provider: String = "",
    expandedCodeBlocks: Set<String>? = null,
    onToggleCodeBlock: ((String) -> Unit)? = null,
    keyPrefix: String = "",
) {
    val yours = chatTurnLabelIsYours(turn)
    val outer = if (yours) {
        Modifier.fillMaxWidth().padding(start = 6.dp, end = TranscriptInset).drawBehind {
            val width = 2.dp.toPx()
            val start = if (layoutDirection == LayoutDirection.Ltr) 0f else size.width - width
            drawRect(colors.accent, topLeft = Offset(start, 0f), size = Size(width, size.height))
        }.padding(start = TranscriptInset - 6.dp)
    } else {
        Modifier.fillMaxWidth().padding(horizontal = TranscriptInset)
    }
    Box(modifier.then(outer)) {
        Column(Modifier.fillMaxWidth().semantics(mergeDescendants = true) {}) {
            Text(chatTurnLabel(turn, provider), fontSize = 12.sp, lineHeight = 18.sp,
                fontWeight = if (chatTurnLabelIsPeer(turn)) FontWeight.SemiBold else null,
                color = if (yours) colors.accent else colors.muted)
            val body = if (turn.fromPhone) phoneTurnText(turn.text) else turn.text
            if (body.isNotEmpty() || turn.attachments.isEmpty()) {
                ChatMarkdown(body, colors, expandedCodeBlocks, onToggleCodeBlock, keyPrefix)
            }
            if (turn.attachments.isNotEmpty()) AttachmentChips(turn.attachments, colors)
            if (turn.cut) Text(CHAT_TURN_CUT, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp, color = colors.muted,
                modifier = Modifier.padding(top = 4.dp))
        }
    }
}
