package local.asb.companion.ui

import androidx.compose.animation.animateContentSize
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.ScrollState
import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.constrainHeight
import androidx.compose.ui.unit.constrainWidth
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import local.asb.companion.data.edgeColor

/** A Markdown subset for chat turns: blocks to render and inline spans of the plain text. Nothing throws and nothing is dropped. */

/** An inline style of a run of text. */
internal enum class MdKind { Bold, Italic, Strike, Code, Link }

/** The [start, end) range of an inline style; ranges may nest. */
internal data class MdSpan(val start: Int, val end: Int, val kinds: Set<MdKind>)

/** The text of an inline run with its spans, offsets into [text]. */
internal data class MdInline(val text: String, val spans: List<MdSpan>)

/** One item of a list: its nesting [depth] (0 to 4), its marker as written, a task box state, and its text. */
internal data class MdEntry(val depth: Int, val marker: String, val task: Boolean?, val text: String)

/** One block of a turn: a heading, a paragraph, a fenced code block, a list, a quote, a rule, or a table. */
internal sealed interface MdBlock {
    data class Heading(val level: Int, val text: String) : MdBlock
    data class Paragraph(val text: String) : MdBlock
    data class Code(val info: String, val code: String) : MdBlock
    data class Items(val entries: List<MdEntry>) : MdBlock
    data class Quote(val blocks: List<MdBlock>) : MdBlock
    data object Rule : MdBlock
    data class Table(val headers: List<String>, val alignments: List<TextAlign>, val rows: List<List<String>>) : MdBlock
}

/** The text size of a heading of [level] 1 to 6. */
internal fun headingSizeSp(level: Int): Int = listOf(17, 15, 14, 13, 13, 13)[level.coerceIn(1, 6) - 1]

/** The blocks of a turn; a block that breaks no rule is plain text. The parser is linear time. */
internal fun mdBlocks(text: String): List<MdBlock> = mdBlocksAt(text, 0)

// Quote nesting is capped so a line of many `>` cannot overflow the stack; deeper text stays a paragraph.
private const val MAX_QUOTE_DEPTH = 8

private fun mdBlocksAt(text: String, quoteDepth: Int): List<MdBlock> {
    val lines = text.split('\n').map { it.trimEnd('\r') }
    val out = ArrayList<MdBlock>()
    val para = ArrayList<String>()
    fun flush() {
        if (para.isNotEmpty()) { out += MdBlock.Paragraph(para.joinToString("\n")); para.clear() }
    }
    var i = 0
    while (i < lines.size) {
        val line = lines[i]
        val trimmed = line.trim()
        val fence = fenceOf(line.trimStart())
        when {
            fence != null -> {
                flush()
                val code = ArrayList<String>()
                i++
                while (i < lines.size && !isFenceClose(lines[i].trimStart(), fence)) {
                    code += lines[i]
                    i++
                }
                // An unclosed fence runs to the end of the turn, as a turn cut by the PC does.
                if (i < lines.size) i++
                out += MdBlock.Code(fence.info, code.joinToString("\n"))
            }
            trimmed.isEmpty() -> { flush(); i++ }
            else -> {
                val heading = atxHeading(line.trimStart())
                val table = if (i + 1 < lines.size && (hasUnescapedPipe(line) || hasUnescapedPipe(lines[i + 1]))) {
                    tableHeader(line, lines[i + 1])
                } else null
                when {
                    heading != null -> { flush(); out += MdBlock.Heading(heading.first, heading.second); i++ }
                    isThematicBreak(trimmed) -> { flush(); out += MdBlock.Rule; i++ }
                    trimmed.startsWith(">") -> {
                        flush()
                        val inner = ArrayList<String>()
                        while (i < lines.size && lines[i].trimStart().startsWith(">")) {
                            val rest = lines[i].trimStart().substring(1)
                            inner += if (rest.startsWith(" ")) rest.substring(1) else rest
                            i++
                        }
                        val blocks = if (quoteDepth >= MAX_QUOTE_DEPTH) listOf(MdBlock.Paragraph(inner.joinToString("\n")))
                            else mdBlocksAt(inner.joinToString("\n"), quoteDepth + 1)
                        out += MdBlock.Quote(blocks)
                    }
                    listEntry(line) != null -> {
                        flush()
                        val entries = ArrayList<MdEntry>()
                        while (i < lines.size) {
                            entries += listEntry(lines[i]) ?: break
                            i++
                        }
                        out += MdBlock.Items(entries)
                    }
                    table != null -> {
                        flush()
                        i += 2
                        val rows = ArrayList<List<String>>()
                        while (i < lines.size && isTableBodyLine(lines[i])) {
                            val cells = tableCells(lines[i++])
                            rows += List(table.headers.size) { cells.getOrElse(it) { "" } }
                        }
                        out += table.copy(rows = rows)
                    }
                    else -> { para += line; i++ }
                }
            }
        }
    }
    flush()
    return out
}

private class Fence(val char: Char, val length: Int, val info: String)

private fun fenceOf(line: String): Fence? {
    val char = line.firstOrNull() ?: return null
    if (char != '`' && char != '~') return null
    var count = 0
    while (count < line.length && line[count] == char) count++
    if (count < 3) return null
    return Fence(char, count, line.substring(count).trim())
}

private fun isFenceClose(line: String, fence: Fence): Boolean {
    var count = 0
    while (count < line.length && line[count] == fence.char) count++
    return count >= fence.length && line.substring(count).isBlank()
}

private fun atxHeading(line: String): Pair<Int, String>? {
    var count = 0
    while (count < line.length && line[count] == '#') count++
    if (count !in 1..6) return null
    if (count < line.length && line[count] != ' ' && line[count] != '\t') return null
    var text = line.substring(count).trim()
    // A closing run of # is no content when a space comes before it.
    val end = text.trimEnd('#').length
    if (end < text.length && (end == 0 || text[end - 1] == ' ')) text = text.take(end).trimEnd()
    return count to text
}

internal fun isThematicBreak(line: String): Boolean {
    val compact = line.filter { it != ' ' && it != '\t' }
    return compact.length >= 3 && compact.all { it == compact[0] } && compact[0] in "-*_"
}

private fun hasUnescapedPipe(line: String): Boolean {
    var i = 0
    while (i < line.length) {
        when {
            line[i] == '\\' && i + 1 < line.length && (line[i + 1] == '|' || line[i + 1] == '\\') -> i += 2
            line[i] == '|' -> return true
            else -> i++
        }
    }
    return false
}

private fun tableCells(line: String): List<String> {
    val text = line.trim().removePrefix("|")
    if (text.isEmpty()) return emptyList()
    val cells = ArrayList<String>()
    var cell = StringBuilder()
    var i = 0
    while (i < text.length) {
        val ch = text[i++]
        when {
            ch == '\\' && text.getOrNull(i) == '|' -> cell.append(text[i++])
            ch == '\\' && text.getOrNull(i) == '\\' -> cell.append(ch).append(text[i++])
            ch == '|' -> {
                cells += cell.toString().trim()
                if (i == text.length) return cells
                cell = StringBuilder()
            }
            else -> cell.append(ch)
        }
    }
    cells += cell.toString().trim()
    return cells
}

private fun tableHeader(line: String, separator: String): MdBlock.Table? {
    val cells = tableCells(separator)
    if (cells.isEmpty()) return null
    val alignments = cells.map { cell ->
        val dashes = cell.removePrefix(":").removeSuffix(":")
        if (dashes.isEmpty() || dashes.any { it != '-' }) return null
        when {
            cell.startsWith(':') && cell.endsWith(':') -> TextAlign.Center
            cell.endsWith(':') -> TextAlign.End
            else -> TextAlign.Start
        }
    }
    val headers = tableCells(line)
    return if (headers.isNotEmpty() && headers.size == alignments.size) {
        MdBlock.Table(headers, alignments, emptyList())
    } else null
}

private fun isTableBodyLine(line: String): Boolean {
    val text = line.trim()
    return text.isNotEmpty() && !text.startsWith('>') && atxHeading(text) == null && fenceOf(text) == null &&
        !isThematicBreak(text) && listEntry(line) == null
}

/** One list item of [line], or null when the line is no list line; 2 or more spaces of indent is one level, at most 4. */
internal fun listEntry(line: String): MdEntry? {
    val indent = line.length - line.trimStart().length
    val text = line.trimStart()
    if (text.isEmpty()) return null
    val marker: String
    var rest: String
    val first = text[0]
    if (first == '-' || first == '*' || first == '+') {
        if (text.length == 1) { marker = first.toString(); rest = "" }
        else if (text[1] == ' ' || text[1] == '\t') { marker = first.toString(); rest = text.substring(1).trimStart() }
        else return null
    } else if (first.isDigit()) {
        var digits = 0
        while (digits < text.length && text[digits].isDigit()) digits++
        if (digits > 9 || digits >= text.length) return null
        if (text[digits] != '.' && text[digits] != ')') return null
        if (digits + 1 < text.length && text[digits + 1] != ' ' && text[digits + 1] != '\t') return null
        marker = text.substring(0, digits + 1)
        rest = text.substring(digits + 1).trimStart()
    } else return null
    var task: Boolean? = null
    if (rest.length >= 3 && rest[0] == '[' && rest[2] == ']' && (rest[1] == ' ' || rest[1] == 'x' || rest[1] == 'X')) {
        if (rest.length == 3) { task = rest[1] != ' '; rest = "" }
        else if (rest[3] == ' ' || rest[3] == '\t') { task = rest[1] != ' '; rest = rest.substring(4).trimStart() }
    }
    // 2 or more spaces of indent is the next level; at most 4 levels (0 to 3).
    return MdEntry((indent / 2).coerceAtMost(3), marker, task, rest)
}

/** The inline spans of [text]; [depth] caps the nesting of styles (at most 6 levels). */
internal fun mdInline(text: String, depth: Int = 0): MdInline {
    val out = StringBuilder(text.length)
    val spans = ArrayList<MdSpan>()
    val missing = HashSet<String>()
    var noAutolinkBefore = 0

    // The next index of [closer] at or after [from]. A miss is final and a found position stays the first one for a later
    // [from] up to it, so a long line of openers scans once: linear time.
    val last = HashMap<String, Int>()
    fun find(from: Int, closer: String): Int {
        if (closer in missing) return -1
        val cached = last[closer]
        if (cached != null && cached >= from) return cached
        val at = text.indexOf(closer, from)
        if (at < 0) missing += closer else last[closer] = at
        return at
    }
    fun inner(from: Int, to: Int) {
        if (from >= to) return
        if (depth >= 6) { out.append(text, from, to); return }
        val child = mdInline(text.substring(from, to), depth + 1)
        val start = out.length
        out.append(child.text)
        child.spans.forEach { spans += MdSpan(it.start + start, it.end + start, it.kinds) }
    }
    fun styled(from: Int, to: Int, kinds: Set<MdKind>) {
        val start = out.length
        inner(from, to)
        spans += MdSpan(start, out.length, kinds)
    }

    var i = 0
    while (i < text.length) {
        val char = text[i]
        when {
            char == '\\' && i + 1 < text.length && isAsciiPunctuation(text[i + 1]) -> {
                out.append(text[i + 1]); i += 2
            }
            char == '`' -> {
                val close = find(i + 1, "`")
                if (close <= i + 1) { out.append('`'); i++ } else {
                    var code = text.substring(i + 1, close)
                    if (code.length >= 2 && code.first() == ' ' && code.last() == ' ' && code.any { it != ' ' }) {
                        code = code.substring(1, code.length - 1)
                    }
                    val start = out.length
                    out.append(code)
                    spans += MdSpan(start, out.length, setOf(MdKind.Code))
                    i = close + 1
                }
            }
            char == '!' && text.startsWith("![", i) && ")" !in missing -> {
                // An image shows as its alt text in brackets and is never loaded.
                val close = find(i + 2, "](")
                val end = if (close < 0) -1 else find(close + 2, ")")
                if (close < 0 || end < 0) { out.append('!'); i++ } else {
                    out.append('['); inner(i + 2, close); out.append(']')
                    i = end + 1
                }
            }
            char == '[' && ")" !in missing -> {
                // A link shows its text without the destination or a click action.
                val close = find(i + 1, "](")
                val end = if (close < 0) -1 else find(close + 2, ")")
                if (close < 0 || end < 0) { out.append('['); i++ } else {
                    styled(i + 1, close, setOf(MdKind.Link))
                    i = end + 1
                }
            }
            char == '<' && i >= noAutolinkBefore -> {
                // shortcut: an autolink longer than 2048 characters shows as plain text; raise when a session needs it.
                // A far `>` is the first one, so no `<` up to that distance can open an autolink: skip the search there.
                val close = find(i + 1, ">")
                if (close < 0 || close - i > 2048 || !isAutolink(text.substring(i + 1, close))) {
                    if (close >= 0 && close - i > 2048) noAutolinkBefore = close - 2048
                    out.append('<'); i++
                } else {
                    val start = out.length
                    out.append(text, i + 1, close)
                    spans += MdSpan(start, out.length, setOf(MdKind.Link))
                    i = close + 1
                }
            }
            text.startsWith("***", i) -> {
                val close = find(i + 3, "***")
                if (close <= i + 3) { out.append("***"); i += 3 } else {
                    styled(i + 3, close, setOf(MdKind.Bold, MdKind.Italic))
                    i = close + 3
                }
            }
            text.startsWith("**", i) -> {
                val close = find(i + 2, "**")
                if (close <= i + 2) { out.append("**"); i += 2 } else {
                    styled(i + 2, close, setOf(MdKind.Bold))
                    i = close + 2
                }
            }
            text.startsWith("__", i) -> {
                val close = find(i + 2, "__")
                if (close <= i + 2 || isWord(text.getOrNull(i - 1)) || isWord(text.getOrNull(close + 2))) {
                    out.append("__"); i += 2
                } else {
                    styled(i + 2, close, setOf(MdKind.Bold))
                    i = close + 2
                }
            }
            text.startsWith("~~", i) -> {
                val close = find(i + 2, "~~")
                if (close <= i + 2) { out.append("~~"); i += 2 } else {
                    styled(i + 2, close, setOf(MdKind.Strike))
                    i = close + 2
                }
            }
            char == '*' -> {
                val close = find(i + 1, "*")
                if (close <= i + 1) { out.append('*'); i++ } else {
                    styled(i + 1, close, setOf(MdKind.Italic))
                    i = close + 1
                }
            }
            char == '_' -> {
                // An underscore is no italic marker inside a word.
                val close = find(i + 1, "_")
                if (close <= i + 1 || isWord(text.getOrNull(i - 1)) || isWord(text.getOrNull(close + 1))) {
                    out.append('_'); i++
                } else {
                    styled(i + 1, close, setOf(MdKind.Italic))
                    i = close + 1
                }
            }
            else -> { out.append(char); i++ }
        }
    }
    return MdInline(out.toString(), spans)
}

private fun isWord(char: Char?): Boolean = char != null && (char.isLetterOrDigit() || char == '_')

private fun isAsciiPunctuation(char: Char): Boolean =
    char in '!'..'/' || char in ':'..'@' || char in '['..'`' || char in '{'..'~'

/** `<scheme:...>` with a letter first in the scheme and no space or bracket in the body. */
private fun isAutolink(body: String): Boolean {
    val colon = body.indexOf(':')
    if (colon < 1 || colon == body.length - 1) return false
    val scheme = body.substring(0, colon)
    if (!scheme[0].isLetter()) return false
    if (!scheme.all { it.isLetterOrDigit() || it == '+' || it == '.' || it == '-' }) return false
    return body.none { it == ' ' || it == '<' || it == '>' }
}

/** [inline] as text styles. Links have no styling or click action of their own. */
internal fun mdAnnotated(inline: MdInline, colors: ActivityColors): AnnotatedString = buildAnnotatedString {
    append(inline.text)
    for (span in inline.spans) {
        var style = SpanStyle()
        if (MdKind.Bold in span.kinds) style = style.copy(fontWeight = FontWeight.Bold)
        if (MdKind.Italic in span.kinds) style = style.copy(fontStyle = FontStyle.Italic)
        if (MdKind.Strike in span.kinds) style = style.copy(textDecoration = TextDecoration.LineThrough)
        if (MdKind.Code in span.kinds) style = style.copy(fontFamily = FontFamily.Monospace, background = colors.track)
        if (style != SpanStyle()) addStyle(style, span.start, span.end)
    }
}

/** A code block taller than this folds to [CODE_FOLD_PREVIEW] lines with a button to open it. */
internal const val CODE_FOLD_THRESHOLD = 24
internal const val CODE_FOLD_PREVIEW = 10

/** The number of lines in a code block, or 0 when it is empty. */
internal fun codeLineCount(code: String): Int = if (code.isEmpty()) 0 else code.split('\n').size

/** Whether a code block is taller than [CODE_FOLD_THRESHOLD] and folds by default. */
internal fun shouldFoldCode(code: String): Boolean = codeLineCount(code) > CODE_FOLD_THRESHOLD

/** The code text to render: the first [CODE_FOLD_PREVIEW] lines while folded, or all of [code]. */
internal fun foldedCodeText(code: String, expanded: Boolean): String =
    if (!expanded && shouldFoldCode(code)) code.split('\n').take(CODE_FOLD_PREVIEW).joinToString("\n") else code

/** The label of the fold button under a tall code block. */
internal fun codeFoldButtonText(lineCount: Int, expanded: Boolean): String =
    if (expanded) "Show fewer lines" else "Show all $lineCount lines"

/** One turn's text as Markdown blocks, full width of the screen. */
@Composable
internal fun ChatMarkdown(
    text: String,
    colors: ActivityColors,
    expandedCodeBlocks: Set<String>? = null,
    onToggleCodeBlock: ((String) -> Unit)? = null,
    keyPrefix: String = "",
) {
    val blocks = remember(text) { mdBlocks(text) }
    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        blocks.forEachIndexed { index, block ->
            MdBlockView(block, colors, expandedCodeBlocks, onToggleCodeBlock, "$keyPrefix/$index")
        }
    }
}

/** The styled text of an inline run, parsed once for [text] and [colors]: a fold tap recomposes every visible block. */
@Composable
private fun rememberInline(text: String, colors: ActivityColors): AnnotatedString =
    remember(text, colors) { mdAnnotated(mdInline(text), colors) }

@Composable
private fun MdBlockView(
    block: MdBlock,
    colors: ActivityColors,
    expandedCodeBlocks: Set<String>?,
    onToggleCodeBlock: ((String) -> Unit)?,
    blockKey: String,
) {
    when (block) {
        is MdBlock.Heading -> Text(rememberInline(block.text, colors), fontSize = headingSizeSp(block.level).sp,
            fontWeight = FontWeight.Bold, fontFamily = FontFamily.Monospace, letterSpacing = 0.sp,
            color = colors.text, modifier = Modifier.semantics(mergeDescendants = true) { heading() })
        is MdBlock.Paragraph -> Text(rememberInline(block.text, colors), fontSize = 14.sp, lineHeight = 22.sp,
            fontFamily = FontFamily.Monospace, letterSpacing = 0.sp, color = colors.text)
        // Only a block that folds changes its height by a tap. A smaller block that grows with a turn must not animate: the scroll
        // to the end would run before the animation ends and stop short.
        is MdBlock.Code -> Box(Modifier.fillMaxWidth().background(colors.track, RoundedCornerShape(4.dp))
            .then(if (shouldFoldCode(block.code)) Modifier.animateContentSize() else Modifier)) {
            val scroll = rememberScrollState()
            val lineCount = codeLineCount(block.code)
            val foldable = lineCount > CODE_FOLD_THRESHOLD
            var localExpanded by remember(blockKey) { mutableStateOf(false) }
            val expanded = if (expandedCodeBlocks != null && onToggleCodeBlock != null) {
                blockKey in expandedCodeBlocks
            } else localExpanded
            val onToggle = {
                if (expandedCodeBlocks != null && onToggleCodeBlock != null) onToggleCodeBlock(blockKey)
                else localExpanded = !localExpanded
            }
            Column(Modifier.fillMaxWidth()) {
                Column(Modifier.fillMaxWidth().heightIn(min = 48.dp).horizontalScroll(scroll).padding(8.dp)) {
                    Text(foldedCodeText(block.code, expanded), fontFamily = FontFamily.Monospace, fontSize = 12.sp,
                        lineHeight = 18.sp, color = colors.text, softWrap = false)
                }
                HorizontalScrollIndicator(scroll, colors.track, colors.text, Modifier.padding(horizontal = 8.dp, vertical = 4.dp))
                if (foldable) {
                    TextButton(
                        onClick = onToggle,
                        colors = ButtonDefaults.textButtonColors(contentColor = colors.choice),
                        modifier = Modifier.padding(start = 8.dp, bottom = 8.dp).heightIn(min = 48.dp),
                    ) {
                        Text(codeFoldButtonText(lineCount, expanded), fontSize = 12.sp)
                    }
                }
            }
        }
        is MdBlock.Items -> Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
            block.entries.forEach { MdEntryView(it, colors) }
        }
        is MdBlock.Quote -> Row(Modifier.fillMaxWidth().height(IntrinsicSize.Min)) {
            Box(Modifier.width(2.dp).fillMaxHeight().background(colors.edge))
            Column(Modifier.padding(start = 8.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                block.blocks.forEachIndexed { childIndex, child ->
                    MdBlockView(child, colors, expandedCodeBlocks, onToggleCodeBlock, "$blockKey/q$childIndex")
                }
            }
        }
        MdBlock.Rule -> Box(Modifier.fillMaxWidth().height(1.dp).background(colors.divider))
        is MdBlock.Table -> MdTableView(block, colors)
    }
}

/**
 * The color of table rule [index] (0 is under the header): never stronger than the turn [divider], so a full-color rule always
 * starts a new turn.
 */
internal fun tableRuleColor(index: Int, divider: Color): Color = if (index == 0) divider else divider.copy(alpha = .45f)

@Composable
private fun MdTableView(table: MdBlock.Table, colors: ActivityColors) {
    if (table.headers.isEmpty()) return
    val scroll = rememberScrollState()
    val columns = table.headers.size
    val rows = remember(table) {
        listOf(table.headers) + table.rows.map { row -> List(columns) { row.getOrElse(it) { "" } } }
    }
    val dividerCount = maxOf(1, rows.size - 1)
    Column(Modifier.fillMaxWidth()) {
        HorizontalScrollIndicator(scroll, colors.background, colors.text, Modifier.padding(top = 12.dp, bottom = 4.dp))
        Layout(modifier = Modifier.fillMaxWidth().horizontalScroll(scroll), content = {
            rows.forEachIndexed { row, cells ->
                cells.forEachIndexed { column, cell ->
                    Text(rememberInline(cell, colors), fontSize = 13.sp, color = colors.text,
                        fontFamily = FontFamily.Monospace, letterSpacing = 0.sp,
                        fontWeight = if (row == 0) FontWeight.SemiBold else null,
                        textAlign = table.alignments.getOrElse(column) { TextAlign.Start },
                        modifier = Modifier.padding(horizontal = 6.dp, vertical = 4.dp))
                }
            }
            repeat(dividerCount) { HorizontalDivider(thickness = 1.dp, color = tableRuleColor(it, colors.divider)) }
        }) { children, constraints ->
            val maxColumn = 240.dp.roundToPx()
            val widths = IntArray(columns) { column ->
                rows.indices.maxOf { row ->
                    children[row * columns + column].maxIntrinsicWidth(Constraints.Infinity).coerceAtMost(maxColumn)
                }
            }
            val width = constraints.constrainWidth(widths.sum())
            val cells = rows.indices.map { row ->
                widths.mapIndexed { column, cellWidth ->
                    children[row * columns + column].measure(Constraints.fixedWidth(cellWidth))
                }
            }
            val heights = cells.map { row -> row.maxOf { it.height } }
            val dividerHeight = 1.dp.roundToPx().coerceAtLeast(1)
            val dividerBase = rows.size * columns
            val dividers = List(dividerCount) { index ->
                children[dividerBase + index].measure(Constraints.fixed(width, dividerHeight))
            }
            val height = heights.sum() + dividers.sumOf { it.height }
            layout(width, constraints.constrainHeight(height)) {
                var y = 0
                cells.forEachIndexed { row, line ->
                    var x = 0
                    line.forEach { cell ->
                        cell.placeRelative(x, y)
                        x += cell.width
                    }
                    y += heights[row]
                    if (row < dividers.size) {
                        val divider = dividers[row]
                        divider.placeRelative(0, y)
                        y += divider.height
                    }
                }
            }
        }
    }
}

/** The thumb start and end fractions in [0f, 1f], or null when content does not overflow. */
internal fun scrollThumbRange(value: Int, maxValue: Int, viewport: Int): Pair<Float, Float>? {
    if (maxValue <= 0 || maxValue == Int.MAX_VALUE) return null
    val vp = viewport.coerceAtLeast(1)
    val fraction = (vp.toFloat() / (vp.toFloat() + maxValue.toFloat())).coerceIn(0.15f, 1f)
    val progress = (value.toFloat() / maxValue.toFloat()).coerceIn(0f, 1f)
    val start = progress * (1f - fraction)
    return start to (start + fraction)
}

/** The color of the horizontal scroll thumb: at least 3:1 contrast against [surface]. */
internal fun scrollThumbColor(surface: Color, text: Color): Color =
    hexColor(edgeColor(surface.hex(), text.hex(), .45, listOf(surface.hex())))

@Composable
private fun HorizontalScrollIndicator(scroll: ScrollState, surface: Color, text: Color, modifier: Modifier) {
    if (scroll.maxValue == Int.MAX_VALUE) return
    val range = scrollThumbRange(scroll.value, scroll.maxValue, scroll.viewportSize) ?: return
    val thumb = remember(surface, text) { scrollThumbColor(surface, text) }
    Canvas(modifier.fillMaxWidth().height(3.dp).testTag("chat-scroll-thumb")) {
        drawRoundRect(
            color = thumb,
            topLeft = Offset(range.first * size.width, 0f),
            size = Size((range.second - range.first) * size.width, size.height),
            cornerRadius = CornerRadius(size.height / 2f, size.height / 2f),
        )
    }
}

/** One list item: the marker (or its task box) and the text, hanging under it, indented by its depth. */
@Composable
private fun MdEntryView(entry: MdEntry, colors: ActivityColors) {
    Row(Modifier.fillMaxWidth().padding(start = (entry.depth * 16).dp)) {
        val marker = entry.task?.let { if (it) "☑" else "☐" } ?: entry.marker
        Text(marker, fontSize = 14.sp, lineHeight = 22.sp, fontFamily = FontFamily.Monospace, letterSpacing = 0.sp,
            color = colors.muted, modifier = Modifier.padding(end = 6.dp))
        Text(rememberInline(entry.text, colors), fontSize = 14.sp, lineHeight = 22.sp, color = colors.text,
            fontFamily = FontFamily.Monospace, letterSpacing = 0.sp, modifier = Modifier.weight(1f))
    }
}
