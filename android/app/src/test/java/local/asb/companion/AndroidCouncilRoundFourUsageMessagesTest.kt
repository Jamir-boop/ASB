package local.asb.companion

import androidx.compose.ui.unit.dp
import local.asb.companion.ui.machineStateEnd
import local.asb.companion.ui.factLines
import org.junit.Assert.assertEquals
import org.junit.Test

// Android council round 4: machine facts in the Usage view.
class AndroidCouncilRoundFourUsageMessagesTest {
    @Test fun machineStateBreaksOnlyBetweenWholeFacts() {
        // 6 px per character: a fixed measure for the split.
        val measure = { text: String -> text.length * 6f }
        val line = "Offline · seen Oct 14, 2025, 08:44"
        val seen = "seen\u00a0Oct\u00a014,\u00a02025,\u00a008:44"
        assertEquals(listOf("Offline · $seen"), factLines(line, 400f, measure))
        // At the break the ` · ` goes, and the words of the seen fact stay on one line.
        assertEquals(listOf("Offline", seen), factLines(line, 150f, measure))
        // Only a fact wider than the row breaks inside, between its words.
        assertEquals(listOf("Offline", "seen Oct 14, 2025, 08:44"), factLines(line, 100f, measure))
        // The state runs under the bar up to the value column: 84 dp value, the share column, two 8 dp gaps.
        assertEquals(144.dp, machineStateEnd(44.dp))
    }
}
