package local.asb.companion.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.layout.union
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.systemBars
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.ColorScheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Icon
import androidx.compose.material3.Surface
import androidx.compose.material3.SwitchColors
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.remember
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import local.asb.companion.R
import androidx.compose.ui.graphics.toArgb
import local.asb.companion.data.APP_COLORS
import local.asb.companion.data.MACHINE_HUES
import local.asb.companion.data.STATUS_COLORS
import local.asb.companion.data.accentGuard
import local.asb.companion.data.statusTextOn
import local.asb.companion.data.Palette
import local.asb.companion.data.contrast
import local.asb.companion.data.contrastFloor
import local.asb.companion.data.edgeColor
import local.asb.companion.data.mixColor
import local.asb.companion.data.usageTokenRamp

val LocalPalette = staticCompositionLocalOf { Palette() }

// Control outlines need 3:1 contrast (WCAG non-text); a custom divider can be almost the background color.
fun controlOutline(palette: Palette): String =
    if (contrast(palette.divider, palette.background) >= 3.0) palette.divider else palette.muted

/** The colors of every switch; an off switch draws only its edge, so the border and thumb carry its 3:1. */
internal data class SwitchStyle(
    val checkedThumb: Color, val checkedTrack: Color, val uncheckedThumb: Color, val uncheckedTrack: Color, val uncheckedBorder: Color,
)

/** The switch style on [surface]: the off track is the surface, its border and thumb the weakest text mix with 3:1 on it. */
internal fun switchStyle(palette: Palette, surface: String = palette.background): SwitchStyle {
    val edge = hexColor(edgeColor(surface, palette.text, .36, listOf(surface)))
    return SwitchStyle(hexColor(palette.background), hexColor(palette.accent), edge, hexColor(surface), edge)
}

@Composable
internal fun asbSwitchColors(palette: Palette, surface: String = palette.background): SwitchColors = switchStyle(palette, surface).let {
    SwitchDefaults.colors(checkedThumbColor = it.checkedThumb, checkedTrackColor = it.checkedTrack, checkedBorderColor = it.checkedTrack,
        uncheckedThumbColor = it.uncheckedThumb, uncheckedTrackColor = it.uncheckedTrack, uncheckedBorderColor = it.uncheckedBorder)
}

// Settings > Appearance > Use the camera area: true draws under the camera hole, false keeps the cutout band clear.
val LocalUseCameraArea = staticCompositionLocalOf { true }

// Fullscreen hides the system bars; without the camera area the insets keep content clear of the cutout.
val SafeContentInsets: WindowInsets
    @Composable get() = if (LocalUseCameraArea.current) WindowInsets.systemBars.union(WindowInsets.ime) else WindowInsets.safeDrawing
val SafeTopBarInsets: WindowInsets
    @Composable get() = SafeContentInsets.only(WindowInsetsSides.Top + WindowInsetsSides.Horizontal)

fun hexColor(value: String): Color = Color(0xff000000L or value.substring(1).toLong(16))

internal fun Color.hex(): String = "#" + Integer.toHexString(toArgb() and 0xffffff).padStart(6, '0')

/** [color] mixed [fraction] of the way from [base], as mixColor (no alpha). */
internal fun mixToward(base: Color, color: Color, fraction: Double): Color = hexColor(mixColor(base.hex(), color.hex(), fraction))

/** The look of a selected choice or of a suggested pill: its fill, its text color, and its text weight. */
internal data class ChoiceStyle(val container: Color, val content: Color, val weight: FontWeight? = null)

/** D17 A, for every choice row (periods, Cost and Tokens, By app and By machine): the neutral track fill, the accent label at 700. */
internal fun selectedChoiceStyle(colors: ActivityColors) = ChoiceStyle(colors.track, colors.choice, FontWeight.Bold)

/** The PC suggested pill (Try again, Show the last 7 days): the solid accent fill, the background as its text. */
internal fun suggestedPillStyle(colors: ActivityColors) = ChoiceStyle(colors.accent, colors.background)

/** The suggested pill shape and its least height in dp. */
internal val SUGGESTED_PILL_SHAPE = CircleShape
internal const val SUGGESTED_PILL_MIN_HEIGHT = 48

// Other and Unknown (#5d6268) move toward the text until they have 3:1 on the background; then each data color too near the
// accent changes only its lightness (the PC accent_guard).
internal fun activityColorsOf(palette: Palette): ActivityColors {
    val floor = contrastFloor(APP_COLORS.getValue(""), palette.text, palette.background, 3.0)
    val guard = { color: String -> hexColor(accentGuard(color, palette.accent, palette.background)) }
    val track = mixColor(palette.background, palette.text, .17)
    val status = STATUS_COLORS.mapValues { (key, color) -> guard(if (key == "unknown") floor else color) }
    val statusText = status + mapOf("accepted" to guard(palette.muted), "written" to guard("#959ba3"))
    return ActivityColors(
        status = status,
        statusText = statusText,
        // Status words drawn as text: 4.5:1 on the background (the PC status_text_on).
        statusWords = statusText.mapValues { hexColor(statusTextOn(it.value.hex(), palette.background, palette.text)) },
        apps = APP_COLORS.mapValues { (key, color) -> guard(if (key == "") floor else color) },
        hues = MACHINE_HUES.map(guard),
        tokens = usageTokenRamp(palette.accent, palette.background).mapValues { hexColor(it.value) },
        background = hexColor(palette.background),
        track = hexColor(track),
        choice = hexColor(contrastFloor(palette.accent, palette.text, track)),
        edge = hexColor(edgeColor(palette.background, palette.text, .36, listOf(palette.background))),
        rule = hexColor(mixColor(palette.background, palette.text, .13)),
        text = hexColor(palette.text),
        muted = hexColor(palette.muted),
        accent = hexColor(palette.accent),
        divider = hexColor(palette.divider),
        error = hexColor(statusTextOn("#f2b8b5", palette.background, palette.text)),
    )
}

// The desktop is dark only, so the app is too: one dark scheme from the PC palette, no dynamic color.
internal fun asbColorScheme(palette: Palette): ColorScheme {
    val background = hexColor(palette.background)
    val text = hexColor(palette.text)
    val accent = hexColor(palette.accent)
    val divider = hexColor(palette.divider)
    val highlight = hexColor(palette.highlight)
    return darkColorScheme(
        primary = accent,
        onPrimary = background,
        background = background,
        onBackground = text,
        surface = background,
        onSurface = text,
        onSurfaceVariant = hexColor(palette.muted),
        outline = divider,
        outlineVariant = divider,
        surfaceVariant = highlight,
        surfaceContainerLowest = highlight,
        surfaceContainerLow = highlight,
        surfaceContainer = highlight,
        surfaceContainerHigh = highlight,
        surfaceContainerHighest = highlight,
        secondaryContainer = accent,
        onSecondaryContainer = background,
        // The message pill uses these two inverse roles; the darkColorScheme defaults give a near-white pill with dark text.
        inverseSurface = hexColor(mixColor(palette.background, palette.text, .10)),
        inverseOnSurface = text,
    )
}

@Composable
fun AsbTheme(palette: Palette, content: @Composable () -> Unit) {
    val scheme = remember(palette) { asbColorScheme(palette) }
    MaterialTheme(colorScheme = scheme) {
        CompositionLocalProvider(LocalPalette provides palette, content = content)
    }
}

/** In-app messages: a small dark pill over the toolbar, the shape of the HyperOS island. A tap closes it. */
@Composable
fun AsbMessagePill(state: SnackbarHostState, toolbarHeight: Dp, modifier: Modifier = Modifier) {
    val palette = LocalPalette.current
    SnackbarHost(state, modifier.windowInsetsPadding(SafeTopBarInsets)
        .padding(top = (toolbarHeight - 36.dp) / 2, start = 16.dp, end = 16.dp)) { data ->
        Surface(
            shape = RoundedCornerShape(50),
            color = MaterialTheme.colorScheme.inverseSurface,
            contentColor = MaterialTheme.colorScheme.inverseOnSurface,
            border = BorderStroke(1.dp, hexColor(mixColor(palette.background, palette.text, .20))),
            modifier = Modifier.clickable(onClickLabel = "Close message") { data.dismiss() },
        ) {
            Row(
                Modifier.heightIn(min = 36.dp).widthIn(max = 480.dp)
                    .padding(start = 10.dp, end = 14.dp, top = 6.dp, bottom = 6.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Icon(painterResource(R.drawable.ic_stat_asb), contentDescription = null,
                    tint = MaterialTheme.colorScheme.primary, modifier = Modifier.size(16.dp))
                Text(data.visuals.message, fontSize = 13.sp, lineHeight = 17.sp,
                    maxLines = 2, overflow = TextOverflow.Ellipsis)
            }
        }
    }
}
