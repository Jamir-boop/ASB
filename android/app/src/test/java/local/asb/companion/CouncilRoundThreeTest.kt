package local.asb.companion

import java.util.TimeZone
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import local.asb.companion.data.APP_COLORS
import local.asb.companion.data.ActivityMachine
import local.asb.companion.data.MACHINE_HUES
import local.asb.companion.data.Metric
import local.asb.companion.data.Palette
import local.asb.companion.data.UsageRow
import local.asb.companion.data.accentGuard
import local.asb.companion.data.statusTextOn
import local.asb.companion.ui.activityColorsOf
import local.asb.companion.ui.appSplit
import local.asb.companion.ui.axisLabels
import local.asb.companion.ui.factLines
import local.asb.companion.ui.hex
import local.asb.companion.ui.machineStateLine
import local.asb.companion.ui.tipOrder
import local.asb.companion.ui.tooltipTitle
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

// The PC values of the Usage council round 3 (scripts/asb-native.py at 7aa7bdd, 02f9c35, and 15d8313).
class CouncilRoundThreeTest {
    @Test fun statusWordsHaveFourAndAHalfToOne() {
        assertEquals("#c47365", statusTextOn("#b56658", "#222226", "#ffffff"))
        assertEquals("#c47465", statusTextOn("#ad5f51", "#222226", "#ffffff"))
        assertEquals("#71777f", statusTextOn("#8c929a", "#ffffff", "#000000"))
        assertEquals("#f5a090", statusTextOn("#f5a090", "#222226", "#ffffff"))
    }

    // ---------- Usage ----------

    private fun utc(body: () -> Unit) {
        val zone = TimeZone.getDefault()
        TimeZone.setDefault(TimeZone.getTimeZone("UTC"))
        try { body() } finally { TimeZone.setDefault(zone) }
    }

    private fun at(text: String) = java.time.Instant.parse(text).toEpochMilli()

    @Test fun theLastTickNamesItsBucket() = utc {
        val measure = { text: String -> 7f * text.length }
        val days = List(7) { at("2026-10-25T00:00:00Z") + it * 86_400_000L }
        assertEquals("Oct 31", axisLabels(days, "day", List(7) { 60f + it * 130f }, 1000f, 4f, measure).last().text)
        val hours = List(24) { at("2026-10-24T00:00:00Z") + it * 3_600_000L }
        assertEquals("23:00", axisLabels(hours, "hour", List(24) { 60f + it * 39f }, 1000f, 4f, measure).last().text)
        val months = List(3) { at(java.time.YearMonth.parse("2026-09").plusMonths(it.toLong()).atDay(1).toString() + "T00:00:00Z") }
        assertEquals(listOf("Sep 2026", "Oct", "Nov"), axisLabels(months, "month", List(3) { 100f + it * 400f }, 1000f, 4f, measure).map { it.text })
        assertEquals("This month so far", tooltipTitle(at("2026-10-01T00:00:00Z"), "month", last = true))
        assertEquals("Oct 31", tooltipTitle(days.last(), "day", last = false))
    }

    @Test fun tooltipSeriesGoHighToLow() {
        assertEquals(listOf(1, 0, 3, 2), tipOrder(listOf(2.0, 5.0, 0.0, 1.0)))
        // Ties keep the series order.
        assertEquals(listOf(1, 0, 2), tipOrder(listOf(1.0, 3.0, 1.0)))
    }

    @Test fun machineStateBreaksOnlyBetweenFacts() = utc {
        val line = machineStateLine(ActivityMachine(state = "offline", lastReportAtMs = at("2026-10-25T14:30:00Z")))
        val measure = { text: String -> 6f * text.length }
        val clock = "14:30"
        // Wide: one line. Narrow: a break between the facts drops the ` · `, and the date keeps no-break spaces.
        assertEquals(listOf("Offline · seen\u00a0Oct\u00a025,\u00a0$clock"), factLines(line, 1000f, measure))
        assertEquals(listOf("Offline", "seen\u00a0Oct\u00a025,\u00a0$clock"), factLines(line, 112f, measure))
        // A fact wider than the column keeps its spaces, so it breaks between words, not inside the time (council r1 issue 11).
        assertEquals(listOf("Offline", "seen Oct 25, $clock"), factLines(line, 50f, measure))
        assertEquals(listOf("Connected"), factLines("Connected", 10f, measure))
        assertFalse(factLines(line, 112f, measure).any { it.endsWith("·") || it.startsWith("·") })
    }

    @Test fun machineRowsSpeakTheirAppSplit() {
        val row = UsageRow("m1", 7218.47, 1.0, listOf("codex" to 2112.17, "claude" to 4854.0, "opencode" to 252.30, "" to 0.0))
        assertEquals("Codex $2,112.17, Claude Code $4,854.00, OpenCode $252.30", appSplit(row, Metric.COST))
        assertEquals("Codex 1.2M", appSplit(UsageRow("m1", 1.2e6, 1.0, listOf("codex" to 1.2e6, "claude" to 0.0)), Metric.TOKENS))
    }

    @Test fun accentGuardMatchesThePcTable() {
        val all = Json.parseToJsonElement(javaClass.getResource("/accent-guard.json")!!.readText()) as JsonArray
        val rows = all.filter { it.jsonObject["kind"]!!.jsonPrimitive.content != "status" }
        assertEquals(12 * (APP_COLORS.size + MACHINE_HUES.size), rows.size)
        val moved = mutableSetOf<String>()
        for (row in rows) {
            val r = row.jsonObject.mapValues { it.value.jsonPrimitive.content }
            assertEquals(r.toString(), r.getValue("guarded"), accentGuard(r.getValue("color"), r.getValue("accent"), r.getValue("background")))
            if (r["color"] != r["guarded"]) moved += "${r["accent"]} ${r["key"]} ${r["guarded"]}"
        }
        assertTrue(moved.toString(), "#bbd1e5 codex #b0b3b7" in moved)
        val slate = activityColorsOf(Palette(background = "#222226", text = "#ffffff", accent = "#bbd1e5"))
        assertEquals("#b0b3b7", slate.apps.getValue("codex").hex())
    }
}
