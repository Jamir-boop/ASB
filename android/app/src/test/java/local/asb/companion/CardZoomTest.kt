package local.asb.companion

import local.asb.companion.ui.cardFontScale
import local.asb.companion.ui.comfortableCardHeight
import local.asb.companion.ui.compactRowHeight
import local.asb.companion.ui.pinchStep
import local.asb.companion.ui.zoomBadgeDescription
import local.asb.companion.ui.zoomBadgeText
import local.asb.companion.ui.zoomLevel
import local.asb.companion.ui.zoomStep
import org.junit.Assert.assertEquals
import org.junit.Test

class CardZoomTest {
    @Test fun zoomStepClampsAndUnknownDefaultsTo100() {
        assertEquals(110, zoomStep(100, 1))
        assertEquals(200, zoomStep(175, 5))
        assertEquals(80, zoomStep(90, -4))
        assertEquals(100, zoomLevel(105))
        assertEquals(125, zoomLevel(125))
    }

    @Test fun pinchAccumulatesIgnoresJitterAndDegenerateChanges() {
        assertEquals(1, pinchStep(1f, 1.15f).first)
        assertEquals(-2, pinchStep(1f, 1 / 1.4f).first)
        var factor = 1f
        var steps = 0
        repeat(10) { val (s, r) = pinchStep(factor, 1.035f); steps += s; factor = r }
        assertEquals(2, steps)
        assertEquals(0, pinchStep(1f, 1.1f).first)
        assertEquals(0 to 1.2f, pinchStep(1.2f, 0f))
        assertEquals(0 to 1.2f, pinchStep(1.2f, Float.NaN))
    }

    @Test fun cardHeightsScaleWithMarksAndKeepCompactTouchMinimum() {
        assertEquals(68f, comfortableCardHeight(1f), .001f)
        assertEquals(128f, comfortableCardHeight(2f), .001f)
        assertEquals(56f, comfortableCardHeight(.8f), .001f)
        assertEquals(48f, compactRowHeight(.8f), .001f)
        assertEquals(64f, compactRowHeight(4f), .001f)
    }

    @Test fun zoomScaleAndBadge() {
        assertEquals("125%", zoomBadgeText(125))
        assertEquals("Zoom 125%. Reset zoom.", zoomBadgeDescription(125))
        assertEquals(1.5f * 1.15f * 1.25f, cardFontScale(1.5f, 1.15f, 125), .001f)
    }
}
