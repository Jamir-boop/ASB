package local.asb.companion.ui

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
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
import local.asb.companion.data.ChatReply
import local.asb.companion.data.ChatTurn
import local.asb.companion.data.Thread
import local.asb.companion.net.AsbApi
import local.asb.companion.net.AsbError
import local.asb.companion.net.MessageReply

/** The words of the states of the chat screen; Off, NoChat, and Failed as the contract names them. */
const val CHAT_OFF = "Turn on Send message text to phones on the PC to see the chat."
const val CHAT_NONE = "This session has no chat to show."
const val CHAT_FAILED = "Cannot load the chat. Retrying."
const val CHAT_OLDER = "Older turns are not shown."

/** The label of a phone turn on the user side. */
const val PHONE_TURN_LABEL = "You, from the phone"

/** The title of the chat top bar while the board row has no title or is gone. */
const val CHAT_TITLE = "Chat"

/** The poll period of the chat screen while it shows. */
const val CHAT_POLL_MS = 5_000L

/** What the screen shows: the last good [reply] (turns and more), the switch off, no chat, or a failed read. */
internal data class ChatState(val reply: ChatReply? = null, val off: Boolean = false, val none: Boolean = false,
    val failed: Boolean = false)

/**
 * The state after a poll gave [result]: Off drops the text at once, NoChat and Failed keep the last turns, and a failed first
 * read shows the retry note alone.
 */
internal fun chatStateAfter(state: ChatState, result: AsbApi.ChatResult): ChatState = when (result) {
    is AsbApi.ChatResult.Shown -> ChatState(reply = result.reply)
    AsbApi.ChatResult.Off -> ChatState(off = true)
    AsbApi.ChatResult.NoChat -> ChatState(none = true)
    AsbApi.ChatResult.Failed -> ChatState(reply = state.reply, failed = true)
}

/**
 * The chats of [load] now and then every [CHAT_POLL_MS] until the collection stops, as the screen shows and leaves. [initial]
 * keeps the turns of a read before a restarted poll (after a send), so a failed read there keeps them too.
 */
internal fun chatPolls(initial: ChatState = ChatState(), load: suspend () -> AsbApi.ChatResult): Flow<ChatState> = flow {
    var state = initial
    while (true) {
        state = chatStateAfter(state, load())
        emit(state)
        delay(CHAT_POLL_MS)
    }
}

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
 * session list, which gives the `@` mention list its rows.
 */
@Composable
fun ChatScreen(api: AsbApi, engine: String, id: String, row: Thread?, sessions: List<Thread>, onBack: () -> Unit) {
    val colors = activityColors()
    var state by remember(id) { mutableStateOf(ChatState()) }
    var composer by remember(id) { mutableStateOf(Composer()) }
    var field by remember(id) { mutableStateOf(TextFieldValue()) }
    var mention by remember(id) { mutableStateOf(Mention()) }
    // The tool runs that the user opened, keyed by the `atMs` of their first item; leaving the screen forgets them.
    var openRuns by remember(id) { mutableStateOf(emptySet<Long>()) }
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
    LaunchedEffect(api, engine, id, lifecycle, pollKey) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            // An older PC sends no chatTools flag: then the chat asks without `tools=1`.
            val tools = api.chatTools(engine)
            chatPolls(latest.value) { api.chat(id, engine, tools = tools) }.collect { next ->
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
    val working = row?.state == "working"
    Scaffold(contentWindowInsets = SafeContentInsets, topBar = {
        ChatTopBar(chatBarTitle(row), chatBarSubtitle(row), chatBarSubtitleSpeech(row), onBack)
    }) { padding ->
        Column(Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding).background(colors.background)) {
            val notice = when {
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
                canMessage == true -> MessageComposer(composer, working, field, mention, onField = {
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
                            val reply = api.sendMessage(id, attempt.messageId, attempt.draft, engine)
                            composer = composer.replied(reply)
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
                canMessage == false -> messageReasonLine(row.messageReason)?.let {
                    Text(it, fontSize = 12.sp, color = colors.muted, modifier = Modifier.padding(horizontal = 16.dp, vertical = 16.dp)
                        .semantics { liveRegion = LiveRegionMode.Polite })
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
        ChatMarkdown(if (turn.fromPhone) phoneTurnText(turn.text) else turn.text, colors)
        if (turn.attachments.isNotEmpty()) AttachmentChips(turn.attachments, colors)
    }
}
