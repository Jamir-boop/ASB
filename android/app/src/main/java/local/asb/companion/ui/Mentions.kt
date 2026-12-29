package local.asb.companion.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.hideFromAccessibility
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import java.text.BreakIterator
import java.text.Normalizer
import java.util.Locale
import local.asb.companion.data.Thread

/** The most candidates that the mention list shows. */
const val MENTION_MAX = 8

/** The title limit of a mention insert, in code points. */
const val MENTION_TITLE_LIMIT = 60

/** How many characters the query grows past its last match before the list closes. */
const val MENTION_GIVE_UP = 3

/** The note of a pick that would pass the message limit. */
const val MENTION_TOO_LONG = "The message is too long."

/** One session of the mention list: what its item shows, and the text that a pick inserts. */
data class MentionItem(
    val title: String,
    val provider: String,
    val machine: String,
    val reference: String,
    val updatedAtMs: Long,
    /** The title starts with the query, so this item sorts above the titles that only contain it. */
    val prefix: Boolean,
    val compactReference: String = "",
)

/**
 * The mention list of the composer: [start] is the `@` in the draft and [end] the cursor, so a pick replaces `@<query>`.
 * [matchedAt] is the query length of the last list with a match (the give-up rule counts from it). [pickedToken] is the text of a
 * pick: that token stays plain text and never opens the list again. [start] -1 is closed.
 */
data class Mention(
    val start: Int = -1,
    val end: Int = -1,
    val query: String = "",
    val matchedAt: Int = 0,
    val items: List<MentionItem> = emptyList(),
    /** The text of a pick (`@Title (reference)`): a token that starts with it is plain text for good. */
    val pickedToken: String = "",
    /** A line under the field, for a pick that would pass the message limit. */
    val note: String = "",
    /** How many sessions matched before the cut to [MENTION_MAX]. */
    val total: Int = 0,
    /** The `@` token (see [mentionQuery]) at which the list gave up: with more letters it has no match either. */
    val gaveUp: Pair<Int, String>? = null,
) {
    val open: Boolean get() = start >= 0

    /** The list shows while it has an item; a query with no match stays open for a while and shows nothing. */
    val shown: Boolean get() = open && items.isNotEmpty()
}

/** The `@` token before [cursor]: its index and the query, or null when that `@` does not open the list. */
fun mentionQuery(text: String, cursor: Int): Pair<Int, String>? {
    if (cursor <= 0 || cursor > text.length) return null
    val at = text.lastIndexOf('@', cursor - 1)
    if (at < 0) return null
    // Only the start of the draft or a space or newline before the `@`: an email-like `a@b` never opens the list.
    if (at > 0 && text[at - 1] != ' ' && text[at - 1] != '\n') return null
    val query = text.substring(at + 1, cursor)
    // A space right after a typed `@` with no pick, and a newline, close the list.
    if (query.contains('\n') || query.firstOrNull() == ' ') return null
    return at to query
}

/** The title of a mention insert: its control characters (newlines and tabs too) removed, cut to [MENTION_TITLE_LIMIT]. */
fun mentionTitle(title: String): String = takeCodePoints(title.filterNot { it.isISOControl() }, MENTION_TITLE_LIMIT)

private val MARKS = Regex("\\p{M}+")

/** Lowercase without accents, so a query matches a title whatever its diacritics. */
internal fun mentionFold(value: String): String =
    MARKS.replace(Normalizer.normalize(value, Normalizer.Form.NFD), "").lowercase(Locale.ROOT)

/** Map an accent-insensitive title match back to whole characters in the displayed title. */
internal fun mentionTitleMatch(title: String, query: String): AnnotatedString {
    val folded = mentionFold(query)
    if (folded.isEmpty()) return AnnotatedString(title)
    val match = mentionFold(title).indexOf(folded)
    if (match < 0) return AnnotatedString(title)
    val chars = BreakIterator.getCharacterInstance(Locale.ROOT).apply { setText(title) }
    var start = 0
    var end = title.length
    var foldedEnd = 0
    var previous = chars.first()
    var current = chars.next()
    while (current != BreakIterator.DONE) {
        foldedEnd += mentionFold(title.substring(previous, current)).length
        if (foldedEnd <= match) start = current
        if (foldedEnd >= match + folded.length) {
            end = current
            break
        }
        previous = current
        current = chars.next()
    }
    return buildAnnotatedString {
        append(title)
        addStyle(SpanStyle(fontWeight = FontWeight.SemiBold), start, end)
    }
}

/**
 * The list for [query]: each session row with a reference, matched by a case- and accent-insensitive "contains" on its shown
 * title and, for a member row, on its machine name; exact prefixes first, then the newest, at most [MENTION_MAX].
 */
fun mentionCandidates(rows: List<Thread>, query: String): List<MentionItem> = mentionMatches(rows, query).take(MENTION_MAX)

/** Every match of [mentionCandidates], before the cut to [MENTION_MAX]. */
internal fun mentionMatches(rows: List<Thread>, query: String): List<MentionItem> {
    val folded = mentionFold(query)
    return rows.mapNotNull { row ->
        val compact = row.compactReference.takeIf(::safeReference).orEmpty()
        if (row.reference.isEmpty() && compact.isEmpty()) return@mapNotNull null
        val title = cardTitle(row)
        val machine = if (row.remote) row.machineName else ""
        val titleFold = mentionFold(title)
        if (folded.isNotEmpty() && !titleFold.contains(folded) && !mentionFold(machine).contains(folded)) return@mapNotNull null
        MentionItem(title, row.providerLabel.ifEmpty { row.provider }, machine, row.reference, row.updatedAtMs,
            folded.isNotEmpty() && titleFold.startsWith(folded), compact)
    }.sortedWith(compareByDescending<MentionItem> { it.prefix }.thenByDescending { it.updatedAtMs })
}

/**
 * The mention state after an edit or a cursor move of [text] at [cursor]: the list of [rows] for its query, kept through a
 * query with no match until it is [MENTION_GIVE_UP] characters past the last match. After that, more letters of the same token
 * do not search [rows] again. A picked token stays closed.
 */
fun mentionAfterEdit(mention: Mention, text: String, cursor: Int, rows: List<Thread>): Mention {
    // A picked token is plain text for good; its mark stays while the text still holds it.
    val picked = mention.pickedToken.takeIf { it.isNotEmpty() && text.contains(it) } ?: ""
    val token = mentionQuery(text, cursor)
    if (token == null || (picked.isNotEmpty() && text.startsWith(picked, token.first))) return Mention(pickedToken = picked)
    val (at, query) = token
    mention.gaveUp?.let { (start, tried) ->
        if (at == start && query.startsWith(tried)) return Mention(pickedToken = picked, gaveUp = mention.gaveUp)
    }
    val matches = mentionMatches(rows, query)
    val items = matches.take(MENTION_MAX)
    if (items.isEmpty()) {
        val matchedAt = if (at == mention.start) mention.matchedAt else query.length
        return if (query.length - matchedAt >= MENTION_GIVE_UP) Mention(pickedToken = picked, gaveUp = token)
        else Mention(at, cursor, query, matchedAt, pickedToken = picked)
    }
    return Mention(at, cursor, query, query.length, items, pickedToken = picked, total = matches.size)
}

/** The mention token of a pick of [item]: `@<title> (<reference>)`, using the compact reference when safe, else the full one. */
fun mentionToken(item: MentionItem): String =
    "@${mentionTitle(item.title)} (${item.compactReference.takeIf(::safeReference) ?: item.reference})"

/** The draft after a pick of [item], or null when the insert would pass [DRAFT_LIMIT]; the caller keeps the text then. */
fun mentionInsert(text: String, mention: Mention, item: MentionItem): String? {
    if (!mention.open) return null
    val next = text.substring(0, mention.start) + mentionToken(item) + " " + text.substring(mention.end)
    return next.takeIf { it.codePointCount(0, it.length) <= DRAFT_LIMIT }
}

/** Header text above the mention list: the [shown] count, and `<shown> of <total>` with a hint when the list is cut. */
internal fun mentionHeader(shown: Int, total: Int): String =
    if (total > shown) "Tap a session to insert · $shown of $total matches, type more to narrow"
    else "Tap a session to insert · $shown ${if (shown == 1) "match" else "matches"}"

/** Normalized vertical thumb range `[start, end]` in `[0f..1f]` for the mention list scroll bar, or null when it does not scroll. */
internal fun mentionScrollThumb(value: Int, maxValue: Int, viewport: Int): Pair<Float, Float>? {
    if (maxValue <= 0 || maxValue == Int.MAX_VALUE) return null
    val vp = viewport.coerceAtLeast(1)
    val fraction = (vp.toFloat() / (vp.toFloat() + maxValue.toFloat())).coerceIn(0.15f, 1f)
    val progress = (value.toFloat() / maxValue.toFloat()).coerceIn(0f, 1f)
    val start = progress * (1f - fraction)
    return start to (start + fraction)
}

/** Maximum rows visible in the mention list at once: with the keyboard open 4 on a window at least 800 dp tall, else 3; 5 otherwise. */
internal fun mentionMaxVisibleRows(imeVisible: Boolean, windowHeight: Dp): Int = when {
    !imeVisible -> 5
    windowHeight >= 800.dp -> 4
    else -> 3
}

/** The second line of a mention row: the app, the member machine, and the row age as the session cards show it. */
internal fun mentionSubtitle(item: MentionItem, nowMs: Long): String =
    listOf(item.provider, item.machine, idleAge(item.updatedAtMs, nowMs)).filter { it.isNotEmpty() }.joinToString(" · ")

/**
 * The mention list above the composer field: a header with the count and dismiss button, then a scrolling list of item buttons.
 * [imeVisible] changes when the keyboard starts or ends its slide, not at each frame of it, so the list does not recompose then.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun MentionList(mention: Mention, colors: ActivityColors, onPick: (MentionItem) -> Unit,
    onDismiss: () -> Unit = {}, imeVisible: Boolean = WindowInsets.isImeVisible) {
    val rowHeights = remember { mutableStateMapOf<Int, Int>() }
    val windowHeight = with(LocalDensity.current) { LocalWindowInfo.current.containerSize.height.toDp() }
    val maxRows = mentionMaxVisibleRows(imeVisible, windowHeight)
    val nowMs = System.currentTimeMillis()
    val visibleCount = minOf(maxRows, mention.items.size)
    val measuredCapPx = (0 until visibleCount).sumOf { rowHeights[it] ?: 0 }
    val maxHeight = if (visibleCount > 0 && (0 until visibleCount).all { (rowHeights[it] ?: 0) > 0 }) {
        with(LocalDensity.current) { measuredCapPx.toDp() }
    } else {
        (maxRows * 48).dp
    }
    val surface = MaterialTheme.colorScheme.surfaceContainer
    val thumbColor = remember(surface, colors.text) { scrollThumbColor(surface, colors.text) }
    val scroll = rememberScrollState()
    val fullyVisible by remember(mention.items, scroll) {
        derivedStateOf {
            var top = -scroll.value
            List(mention.items.size) { index ->
                val height = rowHeights[index] ?: 0
                val visible = height > 0 && top >= 0 && top + height <= scroll.viewportSize
                top += height
                visible
            }
        }
    }
    Column(
        Modifier.fillMaxWidth()
            .background(surface, RoundedCornerShape(8.dp))
            .padding(horizontal = 10.dp, vertical = 4.dp),
    ) {
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            Text(mentionHeader(mention.items.size, mention.total), fontSize = 12.sp, lineHeight = 18.sp,
                letterSpacing = 0.sp, color = colors.muted,
                modifier = Modifier.weight(1f).semantics { liveRegion = LiveRegionMode.Polite })
            IconButton(onClick = onDismiss, modifier = Modifier.size(48.dp)) {
                Icon(Icons.Default.Close, contentDescription = "Dismiss suggestions", tint = colors.muted,
                    modifier = Modifier.size(18.dp))
            }
        }
        // The cap keeps the field and Send on the screen with the keyboard up; the list scrolls inside it.
        Box(
            Modifier.fillMaxWidth().clipToBounds().drawWithContent {
                drawContent()
                mentionScrollThumb(scroll.value, scroll.maxValue, scroll.viewportSize)?.let { (start, end) ->
                    val barWidth = 3.dp.toPx()
                    drawRoundRect(
                        color = thumbColor,
                        topLeft = Offset(size.width - barWidth, start * size.height),
                        size = Size(barWidth, (end - start) * size.height),
                        cornerRadius = CornerRadius(1.5.dp.toPx()),
                    )
                }
            },
        ) {
            Column(
                Modifier.fillMaxWidth()
                    .heightIn(max = maxHeight)
                    .verticalScroll(scroll)
                    .padding(end = if (scroll.maxValue in 1 until Int.MAX_VALUE) 7.dp else 0.dp),
            ) {
                mention.items.forEachIndexed { index, item ->
                    Column(
                        Modifier.fillMaxWidth()
                            .heightIn(min = 48.dp)
                            .onSizeChanged { rowHeights[index] = it.height }
                            .then(if (fullyVisible[index]) {
                                Modifier.clickable(role = Role.Button) { onPick(item) }
                                    .semantics(mergeDescendants = true) { contentDescription = item.title }
                            } else Modifier.clearAndSetSemantics { hideFromAccessibility() }),
                        verticalArrangement = Arrangement.Center,
                    ) {
                        val title = remember(item.title, mention.query) { mentionTitleMatch(item.title, mention.query) }
                        Text(title, maxLines = 1, overflow = TextOverflow.Ellipsis, fontSize = 13.sp,
                            lineHeight = 18.sp)
                        Text(mentionSubtitle(item, nowMs), maxLines = 1, overflow = TextOverflow.Ellipsis, fontSize = 12.sp,
                            lineHeight = 18.sp, letterSpacing = 0.sp, color = colors.muted)
                    }
                }
            }
        }
    }
}
