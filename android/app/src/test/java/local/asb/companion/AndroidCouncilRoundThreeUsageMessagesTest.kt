package local.asb.companion

import local.asb.companion.ui.BarGeom
import local.asb.companion.ui.scrubIndex
import local.asb.companion.ui.usageEmptyWords
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

// Android council round 3: the chart scrub, the Usage empty state, the thread fold names, and the status sentences (PC values).
class AndroidCouncilRoundThreeUsageMessagesTest {
    @Test fun scrubSelectsTheColumnUnderTheFinger() {
        // 24 bars from x 48 to 360 with a 2 px gap: a 13 px slot.
        val geom = BarGeom(48f, 360f, 24, 2f)
        assertEquals(0, scrubIndex(geom, 48f, null))
        assertEquals(0, scrubIndex(geom, geom.column(0).second - .1f, 5))
        assertEquals(1, scrubIndex(geom, geom.column(1).first + .1f, 0))
        assertEquals(23, scrubIndex(geom, 360f, 0))
        // Outside the plot the selection stays.
        assertEquals(7, scrubIndex(geom, 10f, 7))
        assertNull(scrubIndex(geom, 400f, null))
        assertNull(scrubIndex(BarGeom(48f, 360f, 0, 2f), 100f, null))
    }

    @Test fun usageEmptyWordsAreThePcWords() {
        assertEquals("No usage yet" to null, usageEmptyWords("all"))
        assertEquals("No usage in the last 24 hours" to "Show all time", usageEmptyWords("24h"))
        assertEquals("No usage in the last 7 days" to "Show all time", usageEmptyWords("7d"))
        assertEquals("No usage in the last 30 days" to "Show all time", usageEmptyWords("30d"))
        assertEquals("No usage in the last 90 days" to "Show all time", usageEmptyWords("90d"))
    }

}
