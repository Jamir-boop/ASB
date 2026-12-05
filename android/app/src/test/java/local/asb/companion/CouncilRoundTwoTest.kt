package local.asb.companion

import local.asb.companion.data.APP_COLORS
import local.asb.companion.data.MACHINE_HUES
import local.asb.companion.data.Palette
import local.asb.companion.data.accentGuard
import local.asb.companion.data.contrast
import local.asb.companion.data.contrastFloor
import local.asb.companion.data.usageRingNote
import local.asb.companion.data.usageTokenRamp
import local.asb.companion.ui.activityColorsOf
import local.asb.companion.ui.hex
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

// The PC values of the Messages and Usage council round 2 (scripts/asb-native.py).
class CouncilRoundTwoTest {
    @Test fun accentGuardMovesOnlyColorsNearTheAccent() {
        assertEquals("#ac8220", accentGuard("#e0b45a", "#ffb900", "#000000"))
        assertEquals("#b27f3b", accentGuard("#d6a15e", "#ffb900", "#000000"))
        assertEquals("#928d05", accentGuard("#e8e46a", "#ffb900", "#000000"))
        assertEquals("#feccc2", accentGuard("#f5a090", "#e8794f", "#222226"))
        assertEquals("#ffcdbd", accentGuard("#d97757", "#e8794f", "#222226"))
        for ((accent, background) in listOf("#81d0ff" to "#222226", "#7cc4ff" to "#10141c")) {
            val floor = contrastFloor(APP_COLORS.getValue(""), "#ffffff", background, 3.0)
            for (color in APP_COLORS.values + MACHINE_HUES + floor) {
                assertEquals(color, accentGuard(color, accent, background))
            }
        }
    }

    @Test fun guardedColorsKeepTheirContrast() {
        val guarded = accentGuard("#e0b45a", "#ffb900", "#000000")
        assertTrue(contrast(guarded, "#ffb900") >= 2)
        assertTrue(contrast(guarded, "#000000") >= 3)
    }

    @Test fun screensUseTheGuardedColors() {
        val colors = activityColorsOf(Palette(background = "#000000", text = "#ffffff", accent = "#ffb900"))
        assertEquals("#928d05", colors.apps.getValue("grok").hex())
        assertEquals("#b27f3b", colors.hue(3).hex())
        assertEquals(colors.hue(0), colors.hue(MACHINE_HUES.size))
        val blue = activityColorsOf(Palette(background = "#222226", text = "#ffffff", accent = "#81d0ff"))
        assertEquals(contrastFloor("#5d6268", "#ffffff", "#222226", 3.0), blue.apps.getValue("").hex())
    }

    @Test fun tokenRampHasEvenSteps() {
        val keys = listOf("cacheRead", "cacheWrite", "uncached", "output")
        val ramp = { accent: String, background: String -> usageTokenRamp(accent, background).let { r -> keys.map { r.getValue(it) } } }
        // Round 4: each step's chroma scales with its lightness.
        assertEquals(listOf("#765400", "#a27400", "#cf9600", "#ffb900"), ramp("#ffb900", "#000000"))
        assertEquals(listOf("#44728d", "#5890b2", "#6cafd8", "#81d0ff"), ramp("#81d0ff", "#222226"))
        assertEquals(listOf("#3e6687", "#5284ad", "#67a3d5", "#7cc4ff"), ramp("#7cc4ff", "#10141c"))
    }

    @Test fun ringNoteBreaksOnlyBetweenParts() {
        assertEquals("still\u00a0reading · 2\u00a0of\u00a03\u00a0machines · without\u00a01\u00a0unpriced\u00a0model",
            usageRingNote(true, 2, 3, true, 10, 1))
        assertEquals("without\u00a03\u00a0unpriced\u00a0models", usageRingNote(false, 3, 3, true, 10, 3))
        assertEquals("", usageRingNote(false, 3, 3, false, 10, 1))
    }
}
