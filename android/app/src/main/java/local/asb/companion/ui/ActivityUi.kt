package local.asb.companion.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.delay
import local.asb.companion.data.ActivityMachine

/** The surfaces of the activity screens, from the Board palette. */
internal class ActivityColors(val background: Color, val track: Color, val edge: Color, val rule: Color, val text: Color,
    val muted: Color, val accent: Color, val divider: Color, val error: Color,
    val apps: Map<String, Color>, val hues: List<Color>, val tokens: Map<String, Color>,
    /** The label of a selected choice on the [track] fill: the accent with 4.5:1 on it (D17 A). */
    val choice: Color) {
    /** The hue of the machine at [index] in machine order; the list repeats. */
    fun hue(index: Int): Color = hues[index.coerceAtLeast(0) % hues.size]
}

@Composable
internal fun activityColors(): ActivityColors {
    val palette = LocalPalette.current
    return remember(palette) { activityColorsOf(palette) }
}

/** The app colors; Other has 3:1 on the background. */
internal fun appColor(app: String, colors: ActivityColors): Color = colors.apps.getValue(app)

internal fun machineOffline(machine: ActivityMachine?): Boolean = machine == null || machine.state !in setOf("local", "online")

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ActivityTopBar(title: String, onBack: () -> Unit, subtitle: String = "") {
    TopAppBar(windowInsets = SafeTopBarInsets, title = {
        Column {
            Text(title)
            if (subtitle.isNotEmpty()) {
                Text(subtitle, style = MaterialTheme.typography.bodySmall, color = activityColors().muted, maxLines = 1,
                    overflow = TextOverflow.Ellipsis)
            }
        }
    }, navigationIcon = {
        IconButton(onClick = onBack) { Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back") }
    })
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ChoiceRow(choices: List<Pair<String, String>>, selected: String, modifier: Modifier = Modifier,
    descriptions: Map<String, String> = emptyMap(), enabled: Boolean = true, onSelect: (String) -> Unit) {
    val colors = activityColors()
    // A selected disabled choice keeps the track fill with muted text.
    val buttons = SegmentedButtonDefaults.colors(activeContainerColor = colors.track, activeContentColor = colors.choice,
        disabledActiveContainerColor = colors.track, disabledActiveContentColor = colors.muted, disabledInactiveContentColor = colors.muted)
    SingleChoiceSegmentedButtonRow(modifier.fillMaxWidth()) {
        choices.forEachIndexed { index, (value, label) ->
            SegmentedButton(
                selected = selected == value,
                onClick = { onSelect(value) },
                enabled = enabled,
                colors = buttons,
                shape = SegmentedButtonDefaults.itemShape(index, choices.size),
                modifier = Modifier.heightIn(min = 48.dp)
                    .then(descriptions[value]?.let { Modifier.semantics { contentDescription = it } } ?: Modifier),
                icon = {},
            ) { Text(label, maxLines = 2, textAlign = TextAlign.Center, fontWeight = if (selected == value) FontWeight.Bold else null) }
        }
    }
}

/** A 7 dp machine dot: filled for a local or online machine, a 1.5 dp ring for an offline one. */
@Composable
internal fun MachineDot(hue: Color, offline: Boolean) {
    Box(Modifier.size(7.dp).then(
        if (offline) Modifier.border(1.5.dp, hue, CircleShape) else Modifier.background(hue, CircleShape)))
}

/** A machine chip: the dot, the name, and Offline for an offline machine; 22 dp high with a 1 dp divider border. */
@Composable
internal fun MachineChip(machine: ActivityMachine, hue: Color, colors: ActivityColors, modifier: Modifier = Modifier,
    strike: Boolean = false) {
    Row(
        modifier.height(22.dp).border(1.dp, colors.divider, RoundedCornerShape(4.dp)).padding(horizontal = 8.dp)
            .clearAndSetSemantics { contentDescription = "${machine.name}, ${machineStateText(machine)}" },
        horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        MachineDot(hue, machineOffline(machine))
        Text(machine.name, fontSize = 12.sp, color = colors.text, maxLines = 1,
            style = TextStyle(textDecoration = if (strike) TextDecoration.LineThrough else null))
        if (machineOffline(machine)) Text(machineStateText(machine), fontSize = 12.sp, color = colors.muted, maxLines = 1)
    }
}

@Composable
internal fun ActivityLoading() {
    Box(Modifier.fillMaxWidth().padding(48.dp), contentAlignment = Alignment.Center) {
        if (rememberReducedMotion()) StaticLoading() else CircularProgressIndicator()
    }
}

@Composable
internal fun StaticLoading() {
    Text("Loading", Modifier.semantics { stateDescription = "Loading" })
}

/** An error page as [StatePanel]; Try again only where a retry can help ([errorCopy]). */
@Composable
internal fun ActivityError(message: String, colors: ActivityColors, onRetry: () -> Unit) {
    val copy = errorCopy(message)
    StatePanel(copy.title, copy.sentence, colors, if (copy.retry) "Try again" else null, onRetry)
}

/**
 * The empty and error layout of Usage: top-aligned, 24 dp under the period row (or the divider above it), 24 dp side
 * padding; the [title] in titleMedium, 8 dp, one [sentence] in bodyMedium in the caption color, 16 dp, and at most one [action] as
 * the PC suggested pill: an accent fill with the background as its text, at least 48 dp high.
 */
@Composable
internal fun StatePanel(title: String, sentence: String, colors: ActivityColors, action: String? = null, onAction: () -> Unit = {}) {
    Column(Modifier.fillMaxWidth().padding(start = 24.dp, end = 24.dp, top = 24.dp, bottom = 24.dp)
        .semantics { liveRegion = LiveRegionMode.Polite }) {
        Text(title, style = MaterialTheme.typography.titleMedium, color = colors.text)
        Spacer(Modifier.height(8.dp))
        Text(sentence, style = MaterialTheme.typography.bodyMedium, color = colors.muted)
        if (action != null) {
            Spacer(Modifier.height(16.dp))
            Button(onClick = onAction, modifier = Modifier.heightIn(min = SUGGESTED_PILL_MIN_HEIGHT.dp), shape = SUGGESTED_PILL_SHAPE,
                colors = ButtonDefaults.buttonColors(containerColor = colors.accent, contentColor = colors.background)) { Text(action) }
        }
    }
}

@Composable
internal fun SectionTitle(text: String, colors: ActivityColors) {
    Text(text, fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = colors.text, modifier = Modifier.padding(bottom = 6.dp))
}

/** Figures: the UI font with tabular numerals. */
internal val figures: TextStyle @Composable get() = LocalTextStyle.current.merge(TextStyle(fontFeatureSettings = "tnum"))

/** Runs [fetch] now and then every [intervalMs] while the screen is resumed. */
@Composable
internal fun PollWhileResumed(vararg keys: Any?, intervalMs: () -> Long, fetch: suspend () -> Unit) {
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val currentFetch by rememberUpdatedState(fetch)
    val currentInterval by rememberUpdatedState(intervalMs)
    LaunchedEffect(lifecycle, *keys) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            while (true) {
                currentFetch()
                delay(currentInterval())
            }
        }
    }
}

/** The title, the one sentence, and whether Try again can help, of an error on the Usage screen. */
internal data class ErrorCopy(val title: String, val sentence: String, val retry: Boolean)

private const val OLDER_HEAD = "This PC runs an older ASB."

/**
 * An older PC gets no Try again (a retry cannot help) and names Usage; another error is `Cannot load
 * usage` with its message and Try again.
 */
internal fun errorCopy(message: String): ErrorCopy = when {
    message.startsWith(OLDER_HEAD) -> ErrorCopy(OLDER_HEAD.removeSuffix("."), message.removePrefix(OLDER_HEAD).trim(), false)
    else -> ErrorCopy("Cannot load usage", message, true)
}
