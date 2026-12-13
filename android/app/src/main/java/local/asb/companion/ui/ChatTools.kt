package local.asb.companion.ui

import androidx.compose.animation.animateContentSize
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Clear
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.role
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import java.util.Locale
import kotlin.math.roundToInt
import local.asb.companion.R
import local.asb.companion.data.ChatAttachment
import local.asb.companion.data.ChatTurn

/** One entry of the chat list: a text turn, or a run of consecutive tool items. */
internal sealed interface ChatEntry {
    data class Text(val turn: ChatTurn) : ChatEntry

    /**
     * A run of tool items; [count] is its true size (a `more` item adds its count), [failed] and [stopped] the counts by state, and [key] the `atMs`
     * of its first item, which stays the same while polls add items to the run.
     */
    data class Tools(val turns: List<ChatTurn>, val count: Int, val failed: Int, val stopped: Int, val key: Long) : ChatEntry
}

/** The turns split into text turns and tool runs, in order. */
internal fun chatEntries(turns: List<ChatTurn>): List<ChatEntry> {
    val entries = mutableListOf<ChatEntry>()
    var index = 0
    while (index < turns.size) {
        if (turns[index].role != "tool") {
            entries += ChatEntry.Text(turns[index])
            index++
            continue
        }
        val start = index
        while (index < turns.size && turns[index].role == "tool") index++
        val run = turns.subList(start, index)
        entries += ChatEntry.Tools(run, run.sumOf { if (it.more > 0) it.more else 1 }, run.count { it.state == "failed" },
            run.count { it.state == "stopped" }, run.first().atMs)
    }
    return entries
}

/** Counts for the run; omit zero counts by state. */
internal fun chatRunLabel(count: Int, failed: Int, stopped: Int): String = buildString {
    append(if (count == 1) "1 tool call" else "$count tool calls")
    if (failed > 0) append(", $failed failed")
    if (stopped > 0) append(", $stopped stopped")
}

/** The collapsed line styled so only the failed count uses [error], and the rest stays [muted]. */
internal fun chatRunAnnotated(count: Int, failed: Int, stopped: Int, muted: Color, error: Color): AnnotatedString =
    buildAnnotatedString {
        withStyle(SpanStyle(color = muted)) { append(chatRunLabel(count, 0, 0)) }
        if (failed > 0) {
            withStyle(SpanStyle(color = muted)) { append(", ") }
            withStyle(SpanStyle(color = error)) { append("$failed failed") }
        }
        if (stopped > 0) withStyle(SpanStyle(color = muted)) { append(", $stopped stopped") }
    }

/** The TalkBack text of the collapsed line: the label and the open state. */
internal fun chatRunSpeech(count: Int, failed: Int, stopped: Int, open: Boolean): String =
    chatRunLabel(count, failed, stopped) + if (open) ", expanded" else ", collapsed"

/** The TalkBack text of one tool row: `<name>, <label>, <state>`, without an empty label. */
internal fun toolRowSpeech(turn: ChatTurn, stale: Boolean = false): String =
    listOf(turn.name, turn.text, if (stale && turn.state == "running") toolStatusWord(turn.state, stale).orEmpty() else turn.state)
        .filter { it.isNotEmpty() }.joinToString(", ")

/** The line of a `more` item in an open run. */
internal fun moreText(more: Int): String = "and $more more"

/** The status word beside a tool name, or null for completed rows. */
internal fun toolStatusWord(state: String, stale: Boolean = false): String? = when (state) {
    "running" -> if (stale) "Last seen running" else "Running"
    "failed" -> "Failed"
    "stopped" -> "Stopped"
    else -> null
}

/** Whether the tool status word uses the error color. */
internal fun toolStatusIsError(state: String): Boolean = state == "failed"

/** A file size for a chip: `800 B`, `2 KB`, or `1.2 MB`. */
internal fun fileSizeText(size: Long): String = when {
    size < 1024 -> "$size B"
    size < 1024 * 1024 -> "${(size / 1024.0).roundToInt()} KB"
    else -> String.format(Locale.US, "%.1f MB", size / (1024.0 * 1024.0))
}

/**
 * A run of tool items: one collapsed line (`5 tool calls`) that a tap opens, or with its items under the line while it is open; a
 * closed run still shows its failed items under the line. A single item is a row with no line. The line keeps a 48 dp touch
 * target.
 */
@Composable
internal fun ChatToolRun(entry: ChatEntry.Tools, open: Boolean, onToggle: () -> Unit, colors: ActivityColors, stale: Boolean) {
    if (entry.count == 1 && entry.turns.first().more == 0) {
        ToolRow(entry.turns.first(), colors, stale)
        return
    }
    Column(Modifier.fillMaxWidth()) {
        // The clickable target is the whole 48 dp line; TalkBack reads the line and the open state.
        Row(
            modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp)
                .clickable(interactionSource = null, indication = null, role = Role.Button) { onToggle() }
                .clearAndSetSemantics {
                    contentDescription = chatRunSpeech(entry.count, entry.failed, entry.stopped, open)
                    role = Role.Button
                    onClick { onToggle(); true }
                }
                .padding(vertical = 10.dp),
            horizontalArrangement = Arrangement.spacedBy(4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(chatRunAnnotated(entry.count, entry.failed, entry.stopped, colors.muted, colors.error), fontSize = 12.sp,
                lineHeight = 18.sp, letterSpacing = 0.sp, modifier = Modifier.weight(1f))
            // 15 dp puts the arrow center 24 dp from the row end, as in the 48 dp arrow button of a single ToolRow.
            Icon(if (open) Icons.Default.KeyboardArrowUp else Icons.Default.KeyboardArrowDown,
                contentDescription = null, modifier = Modifier.padding(end = 15.dp).size(18.dp).testTag("tool-run-arrow"),
                tint = colors.muted)
        }
        // A closed run keeps its failed items in view, so the reader sees which call failed.
        val shown = if (open) entry.turns else entry.turns.filter { it.state == "failed" }
        if (shown.isNotEmpty()) {
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                for (turn in shown) {
                    if (turn.more > 0) Text(moreText(turn.more), fontSize = 11.sp, color = colors.muted,
                        modifier = Modifier.padding(start = 20.dp))
                    else ToolRow(turn, colors, stale)
                }
            }
        }
    }
}

/**
 * The one text of a tool row: the name in monospace, the status word when not complete (running in the accent, failed in the
 * error color, stopped muted), and the label in the muted color, separated by spaces.
 */
internal fun toolRowText(turn: ChatTurn, stale: Boolean, colors: ActivityColors): AnnotatedString = buildAnnotatedString {
    val word = toolStatusWord(turn.state, stale)
    val wordColor = when {
        toolStatusIsError(turn.state) -> colors.error
        turn.state == "stopped" -> colors.muted
        else -> colors.accent
    }
    listOf(turn.name to SpanStyle(color = colors.text, fontFamily = FontFamily.Monospace),
        word.orEmpty() to SpanStyle(color = wordColor), turn.text to SpanStyle(color = colors.muted))
        .filter { it.first.isNotEmpty() }
        .forEachIndexed { index, (text, style) ->
            if (index > 0) append(" ")
            withStyle(style) { append(text) }
        }
}

/**
 * One tool item: the state icon (muted; failed in the error color) and [toolRowText] on up to 2 lines at the full row width, with
 * the expand arrow at the end of the row when the text is cut.
 */
@Composable
private fun ToolRow(turn: ChatTurn, colors: ActivityColors, stale: Boolean) {
    var expanded by remember(turn.atMs, turn.name, turn.text) { mutableStateOf(false) }
    var overflows by remember(turn.atMs, turn.name, turn.text) { mutableStateOf(false) }
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(6.dp), verticalAlignment = Alignment.Top) {
        // Only the icon and the text share the row speech; the arrow keeps its own semantics.
        Row(
            Modifier.weight(1f).clearAndSetSemantics { contentDescription = toolRowSpeech(turn, stale) },
            horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalAlignment = Alignment.Top,
        ) {
            // 2 dp centers the 14 dp icon on the 18 sp first line.
            val iconModifier = Modifier.padding(top = 2.dp).size(14.dp)
            if (turn.state == "running") {
                Icon(painterResource(R.drawable.ic_tool_hourglass), contentDescription = null, modifier = iconModifier,
                    tint = colors.muted)
            } else {
                val icon = when (turn.state) {
                    "done" -> Icons.Default.Check
                    "failed" -> Icons.Default.Warning
                    else -> Icons.Default.Clear
                }
                Icon(icon, contentDescription = null, modifier = iconModifier,
                    tint = if (turn.state == "failed") colors.error else colors.muted)
            }
            // Animated only while the arrow shows, so only the tap does it: a label that changes with the tool must not, or the
            // scroll to the end of the last run would stop short.
            Text(toolRowText(turn, stale, colors), fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp,
                color = colors.muted, maxLines = if (expanded) Int.MAX_VALUE else 2, overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f).then(if (overflows) Modifier.animateContentSize() else Modifier),
                onTextLayout = {
                    overflows = if (expanded) it.lineCount > 2 else it.lineCount == 2 && it.isLineEllipsized(1)
                })
        }
        if (overflows) {
            IconButton(onClick = { expanded = !expanded }, modifier = Modifier.size(48.dp)) {
                Icon(if (expanded) Icons.Default.KeyboardArrowUp else Icons.Default.KeyboardArrowDown,
                    contentDescription = if (expanded) "Tool description, expanded" else "Tool description, collapsed",
                    modifier = Modifier.size(18.dp), tint = colors.muted)
            }
        }
    }
}

/** Label above the sent attachment chips so the user knows the files live on the PC. */
internal const val ATTACHMENTS_ON_PC = "View these files on the PC."

/** The chips of the files of a phone turn: the name and the size, never a path. */
@Composable
internal fun AttachmentChips(items: List<ChatAttachment>, colors: ActivityColors) {
    Column(Modifier.fillMaxWidth().padding(top = 6.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Text(ATTACHMENTS_ON_PC, fontSize = 12.sp, lineHeight = 18.sp, letterSpacing = 0.sp, color = colors.muted)
        FlowRow(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(6.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp)) {
            for (item in items) Text("${item.name}, ${fileSizeText(item.size)}", fontSize = 12.sp, lineHeight = 18.sp,
                letterSpacing = 0.sp, color = colors.muted,
                modifier = Modifier.border(1.dp, colors.divider, RoundedCornerShape(4.dp))
                    .padding(horizontal = 8.dp, vertical = 3.dp))
        }
    }
}
