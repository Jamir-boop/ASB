package local.asb.companion

import local.asb.companion.data.contrast
import local.asb.companion.data.contrastFloor
import local.asb.companion.data.usageAxis
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

// The PC values of the Usage council round 1 (scripts/asb-native.py).
class CouncilRoundOneTest {
    @Test fun otherHasThreeToOne() {
        assertTrue(contrast(contrastFloor("#5d6268", "#ffffff", "#242424", 3.0), "#242424") >= 3)
        assertEquals("#5d6268", contrastFloor("#5d6268", "#ffffff", "#000000", 3.0))
        assertTrue(contrast(contrastFloor("#5d6268", "#ffffff", "#222226", 3.0), "#222226") >= 3)
    }

    @Test fun axisReachesTheLargestTotal() {
        assertEquals(500.0 to 4, usageAxis(1650.0))
        assertEquals(1000.0 to 3, usageAxis(2470.0))
    }
}
