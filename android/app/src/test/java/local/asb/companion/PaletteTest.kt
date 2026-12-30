package local.asb.companion

import androidx.compose.ui.graphics.Color
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import local.asb.companion.data.AsbJson
import local.asb.companion.data.Dashboard
import local.asb.companion.data.Palette
import local.asb.companion.data.accentGuard
import local.asb.companion.data.contrast
import local.asb.companion.data.contrastFloor
import local.asb.companion.data.lightness
import local.asb.companion.data.luminance
import local.asb.companion.data.mixColor
import local.asb.companion.data.selectedOptionColor
import local.asb.companion.data.quietTones
import local.asb.companion.data.readableColor
import local.asb.companion.data.statusTextOn
import local.asb.companion.data.usageTokenRamp
import local.asb.companion.ui.activityColorsOf
import local.asb.companion.ui.hex
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

// Expected values come from the functions in scripts/asb-native.py, run with python3.
// Java pow can differ from C pow in the last bit, so luminance and contrast use a small tolerance.
class PaletteTest {
    private val custom = Palette("custom", "#101418", "#e8e4dc", "#f0b45a", "#a8a29a", "#3a3f46", "#f0b45a", "#f0b45a")

    @Test fun quietTonesKeepATenLightnessStep() {
        assertEquals(53.585, lightness("#808080"), 1e-3)
        assertEquals(0.0, lightness("#000000"), 1e-12)
        assertEquals(100.0, lightness("#ffffff"), 1e-9)
        for ((palette, expected) in listOf(
            Palette("custom", "#000000", "#ffffff", "#ffb900", "#bcbcbc") to ("#ababab" to "#8f8f8f"),
            Palette("custom", "#10141c", "#e8eaee", "#7cc4ff", "#9aa4b2") to ("#acaeb3" to "#8b94a2"),
            Palette("gnome", "#222226", "#ffffff") to ("#b6b6b7" to "#99999b"),
        )) {
            assertEquals(expected, palette.quietTitle to palette.quietCaption)
            assertTrue(lightness(palette.quietTitle) - lightness(palette.quietCaption) >= 10)
            for (color in listOf(palette.quietTitle, palette.quietCaption)) for (surface in listOf(palette.background, palette.highlight)) {
                assertTrue("$color on $surface", contrast(color, surface) >= 4.5)
            }
        }
        assertEquals("#b2b0ab" to "#99948d", quietTones("#101418", "#e8e4dc", "#a8a29a", .85, "#322c22"))
    }

    @Test fun parseReadsTheDashboardFieldAndFallsBackPerKey() {
        val board = AsbJson.decodeFromString<Dashboard>("""{"palette":{"mode":"custom","colors":{
            "background":"#101418","text":"#E8E4DC","accent":"#f0b45a","muted":"#a8a29a","divider":"#3a3f46",
            "success":"#f0b45a","warning":"#f0b45a","extra":"#000000"},"future":1}}""")
        assertEquals(custom, Palette.parse(board.palette))
        assertNull(Palette.parse(AsbJson.decodeFromString<Dashboard>("{}").palette))
        assertNull(Palette.parse(AsbJson.decodeFromString<Dashboard>("""{"palette":null}""").palette))
        assertNull(Palette.parse(JsonNull))
        for (value in listOf("\"x\"", "7", "[]")) {
            assertNull(Palette.parse(AsbJson.decodeFromString<Dashboard>("""{"palette":$value}""").palette))
        }
        // Bad or missing values take the fallback; muted and divider mix the resolved text into the background.
        val partial = Palette.parse(Json.parseToJsonElement("""{"mode":"other","colors":{
            "background":"#000000","text":"white","accent":"#12345","muted":7,"success":"#00FF00"}}"""))
        assertEquals(Palette("gnome", "#000000", "#ffffff", "#78aeed", mixColor("#000000", "#ffffff", .72),
            mixColor("#000000", "#ffffff", .3), "#00ff00", "#f8e45c"), partial)
        assertEquals(Palette(), Palette.parse(Json.parseToJsonElement("{}")))
        assertEquals("#b8b8b8", partial!!.muted)
    }

    @Test fun savedJsonRoundTripsInTheDashboardShape() {
        assertEquals(custom, Palette.parse(Json.parseToJsonElement(custom.toJson())))
        assertEquals(Palette(), Palette.parse(Json.parseToJsonElement(Palette().toJson())))
        assertEquals("""{"mode":"gnome","colors":{"background":"#222226","text":"#ffffff","accent":"#78aeed",""" +
            """"muted":"#c1c1c2","divider":"#646467","success":"#8ff0a4","warning":"#f8e45c"}}""", Palette().toJson())
    }

    @Test fun controlOutlinesUseMutedWhenTheDividerIsTooClose() {
        // Contrast values from the desktop contrast(): 1.018 and 3.239.
        val black = Palette("custom", "#000000", "#ffffff", "#ffb900", "#bcbcbc", "#030303", "#ffb900", "#ffb900")
        assertEquals("#bcbcbc", local.asb.companion.ui.controlOutline(black))
        assertEquals("#5e5e5e", local.asb.companion.ui.controlOutline(black.copy(divider = "#5e5e5e")))
    }

    // A selected answer option must stay visible (1.6:1 against an unselected one) and readable (4.5:1 for the label and the
    // description) in the default palette, each GNOME accent on the Adwaita dark background, and a black custom palette.
    @Test fun selectedAnswerOptionIsVisibleAndReadableInEveryPalette() {
        val gnome = listOf("#78aeed", "#3584e4", "#2190a4", "#3a944a", "#c88800", "#ed5b00", "#e62d42", "#d56199", "#9141ac", "#6f8396")
        val palettes = gnome.map { Palette(accent = it) } +
            Palette("custom", "#000000", "#ffffff", "#ffb900", "#bcbcbc")
        for (palette in palettes) {
            val selected = selectedOptionColor(palette.background, palette.accent)
            val name = "${palette.background} ${palette.accent} -> $selected"
            assertTrue(name, contrast(selected, palette.background) >= 1.6)
            assertTrue(name, contrast(selected, palette.background) <= 2.0)
            assertTrue(name, contrast(palette.text, selected) >= 4.5)
            assertTrue(name, contrast(palette.muted, selected) >= 4.5)
            // Disabled (the answer sends or was sent): a dimmer fill, still not the unselected background, label 4.5:1 at 72 %.
            val disabled = selectedOptionColor(palette.background, palette.accent, minimumContrast = 1.3)
            assertTrue("$name disabled $disabled", contrast(disabled, palette.background) in 1.3..1.4)
            assertTrue("$name disabled $disabled", contrast(selected, disabled) >= 1.2)
            assertTrue("$name disabled $disabled", contrast(mixColor(disabled, palette.text, .72), disabled) >= 4.5)
        }
        // The owner's black palette: selected #453200, disabled selected #2e2100.
        assertEquals("#2e2100", selectedOptionColor("#000000", "#ffb900", minimumContrast = 1.3))
    }

    @Test fun inspectorTextKeepsFourAndAHalfToOne() {
        assertEquals("#a8a29a", readableColor("#a8a29a", "#e8e4dc", listOf("#101418")))
        val raised = readableColor("#555555", "#ffffff", listOf("#0f0f0f", "#1d1d1d"))
        assertTrue(contrast(raised, "#0f0f0f") >= 4.5 && contrast(raised, "#1d1d1d") >= 4.5)
        assertTrue(contrast("#555555", "#0f0f0f") < 4.5)
        assertEquals(raised, readableColor(raised, "#ffffff", listOf("#0f0f0f", "#1d1d1d")))
    }

    @Test fun accentGuardStatusTextAndTokenRampMatchPc() {
        val rows = Json.parseToJsonElement(javaClass.getResource("/accent-guard.json")!!.readText()) as JsonArray
        assertEquals(10, rows.size)
        for (row in rows) {
            val r = row.jsonObject.mapValues { it.value.jsonPrimitive.content }
            assertEquals(r.toString(), r.getValue("guarded"), accentGuard(r.getValue("color"), r.getValue("accent"), r.getValue("background")))
        }
        assertTrue(contrast(contrastFloor("#5d6268", "#ffffff", "#222226", 3.0), "#222226") >= 3)
        assertEquals("#c47365", statusTextOn("#b56658", "#222226", "#ffffff"))
        assertEquals("#f5a090", statusTextOn("#f5a090", "#222226", "#ffffff"))
        val keys = listOf("cacheRead", "cacheWrite", "uncached", "output")
        assertEquals(listOf("#765400", "#a27400", "#cf9600", "#ffb900"),
            usageTokenRamp("#ffb900", "#000000").let { r -> keys.map { r.getValue(it) } })
        val dark = activityColorsOf(Palette(background = "#222226", text = "#ffffff", accent = "#3584e4"))
        assertTrue(contrast(dark.choice.hex(), dark.track.hex()) >= 4.5)
        val flat = activityColorsOf(Palette(background = "#000000", text = "#ffffff", accent = "#ffb900", muted = "#bcbcbc", divider = "#030303"))
        assertEquals(Color(0xFF000000), flat.background)
        assertEquals(Color(0xFF2B2B2B), flat.track)
        assertEquals(Color(0xFF5C5C5C), flat.edge)
    }
}
