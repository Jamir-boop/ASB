package local.asb.companion

import java.time.Instant
import java.time.LocalDate
import java.time.LocalDateTime
import java.time.ZoneId
import java.util.Locale
import java.util.TimeZone
import local.asb.companion.data.ActivityMachine
import local.asb.companion.data.Thread
import local.asb.companion.data.UsagePrices
import local.asb.companion.data.UsageScan
import local.asb.companion.ui.axisLabels
import local.asb.companion.ui.bucketLabel
import local.asb.companion.ui.bucketProgress
import local.asb.companion.ui.evenAxisLabels
import local.asb.companion.ui.factLines
import local.asb.companion.ui.formatCost
import local.asb.companion.ui.formatCount
import local.asb.companion.ui.formatDate
import local.asb.companion.ui.formatDateYear
import local.asb.companion.ui.formatShare
import local.asb.companion.ui.formatTime
import local.asb.companion.ui.formatTokens
import local.asb.companion.ui.lastReportText
import local.asb.companion.ui.lastUpdateText
import local.asb.companion.ui.machineStateLine
import local.asb.companion.ui.machineStateText
import local.asb.companion.ui.offlineBandAge
import local.asb.companion.ui.partialFirstLabel
import local.asb.companion.ui.pricesText
import local.asb.companion.ui.scanText
import local.asb.companion.ui.cardStateLabel
import local.asb.companion.ui.connectionText
import local.asb.companion.ui.durationText
import local.asb.companion.ui.engineLine
import local.asb.companion.ui.idleAge
import local.asb.companion.ui.limitText
import local.asb.companion.ui.searchOpen
import local.asb.companion.ui.spokenDuration
import local.asb.companion.ui.spokenLimit
import local.asb.companion.ui.stateLabel
import local.asb.companion.ui.tooltipTitle
import local.asb.companion.ui.workingDuration
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class FormatTest {
    private val now = 1_800_000_000_000L

    @Test fun limitCountdownUsesWholeMinutesRoundedUpAndSpokenUnits() {
        val cases = listOf(
            Triple(0L, "0m", "0 minutes"),
            Triple(1L, "1m", "1 minute"),
            Triple(45L, "1m", "1 minute"),
            Triple(59L, "1m", "1 minute"),
            Triple(60L, "1m", "1 minute"),
            Triple(61L, "2m", "2 minutes"),
            Triple(122L, "3m", "3 minutes"),
            Triple(725L, "13m", "13 minutes"),
            Triple(3599L, "1h00m", "1 hour"),
            Triple(3600L, "1h00m", "1 hour"),
            Triple(3601L, "1h01m", "1 hour 1 minute"),
            Triple(3661L, "1h02m", "1 hour 2 minutes"),
            Triple(7200L, "2h00m", "2 hours"),
            Triple(16_330L, "4h33m", "4 hours 33 minutes"),
        )
        for ((seconds, compact, spoken) in cases) {
            assertEquals("Countdown $seconds s", compact, limitText(seconds))
            assertEquals("Spoken limit $seconds s", spoken, spokenLimit(seconds))
        }
    }

    // Values from limit_text and spoken_limit in scripts/asb-native.py.
    @Test fun limitCountdownShowsDaysAndHoursFrom24Hours() {
        val cases = listOf(
            Triple(0L, "0m", "0 minutes"),
            Triple(45L, "1m", "1 minute"),
            Triple(725L, "13m", "13 minutes"),
            Triple(3600L, "1h00m", "1 hour"),
            Triple(16_330L, "4h33m", "4 hours 33 minutes"),
            Triple(86_399L, "23h59m", "23 hours 59 minutes"),
            Triple(86_400L, "1d00h", "1 day"),
            Triple(90_000L, "1d01h", "1 day 1 hour"),
            Triple(176_399L, "2d00h", "2 days"),
            Triple(273_600L, "3d04h", "3 days 4 hours"),
            Triple(604_800L, "7d00h", "7 days"),
        )
        for ((seconds, compact, spoken) in cases) {
            assertEquals("Limit $seconds s", compact, limitText(seconds))
            assertEquals("Spoken limit $seconds s", spoken, spokenLimit(seconds))
        }
        assertEquals("0m", limitText(-1))
        assertEquals("76h00m", workingDuration(now - 273_600_000, now))
    }

    @Test fun noTimeShowsSecondsAndTheMinutesOfATwoUnitTimeHaveTwoDigits() {
        assertEquals("1m", durationText(65))
        assertEquals("12m", durationText(720))
        assertEquals("1h05m", durationText(3900))
        assertEquals("<1m", durationText(5))
        assertEquals("2m", durationText(65, roundUp = true))
        assertEquals("4h32m", limitText(16320))
        assertEquals("3d04h", limitText(3 * 86400 + 4 * 3600))
        assertEquals("5m", limitText(300))
        assertEquals("1 minute", spokenDuration(65))
        assertEquals("less than a minute", spokenDuration(59))
    }

    @Test fun countdownFormattingHandlesLongBoundsWithoutOverflow() {
        for (seconds in listOf(-1L, Long.MIN_VALUE)) {
            assertEquals("<1m", durationText(seconds))
            assertEquals("less than a minute", spokenDuration(seconds))
            assertEquals("0m", durationText(seconds, roundUp = true))
        }
        assertEquals("2562047788015215h30m", durationText(Long.MAX_VALUE))
        assertEquals("2562047788015215 hours 30 minutes", spokenDuration(Long.MAX_VALUE))
        assertEquals("2562047788015215h31m", durationText(Long.MAX_VALUE, roundUp = true))
    }

    @Test fun workingTimeUsesWholeMinutesAndChangesUnitsAtTheBoundary() {
        val cases = listOf(
            0L to "<1m", 999L to "<1m", 1000L to "<1m", 45_000L to "<1m",
            59_999L to "<1m", 60_000L to "1m", 725_000L to "12m",
            3_599_999L to "59m", 3_600_000L to "1h00m", 4_320_000L to "1h12m",
            86_400_000L to "24h00m",
        )
        for ((elapsed, expected) in cases) {
            assertEquals("Elapsed $elapsed ms", expected, workingDuration(now - elapsed, now))
        }
    }

    @Test fun anUnknownOrFutureStartDoesNotInventAWorkingTimer() {
        for (start in listOf(0L, -1L, Long.MIN_VALUE, now + 1, Long.MAX_VALUE)) {
            assertEquals("Start $start", "", workingDuration(start, now))
        }
        assertEquals("", workingDuration(1, Long.MIN_VALUE))
        assertEquals("2562047788015h12m", workingDuration(1, Long.MAX_VALUE))
    }

    @Test fun agesKeepRelativeUnitsIncludingLongerThanAWeek() {
        val cases = listOf(
            0L to "Just now", 59_999L to "Just now", 60_000L to "1m ago", 300_000L to "5m ago",
            3_599_999L to "59m ago", 3_600_000L to "1h ago", 10_800_000L to "3h ago",
            86_399_999L to "23h ago", 86_400_000L to "1d ago", 172_800_000L to "2d ago",
            1_209_600_000L to "14d ago",
        )
        for ((elapsed, expected) in cases) {
            assertEquals("Age $elapsed ms", expected, idleAge(now - elapsed, now))
        }
    }

    @Test fun missingAndFutureDatesAreSafeAtLongBounds() {
        for (updated in listOf(0L, -1L, Long.MIN_VALUE)) assertEquals("No date", idleAge(updated, now))
        assertEquals("Just now", idleAge(now + 1, now))
        assertEquals("Just now", idleAge(Long.MAX_VALUE, now))
        assertEquals("Just now", idleAge(1, Long.MIN_VALUE))
        assertEquals("106751991167d ago", idleAge(1, Long.MAX_VALUE))
    }

    @Test fun stateLabelsUseTheKnownStatesAndFallbackToUnknown() {
        for ((state, label) in listOf("working" to "Working", "waiting" to "Waiting", "idle" to "Idle",
            "unknown" to "Unknown", "" to "Unknown", "other" to "Unknown")) {
            assertEquals(label, stateLabel(state))
        }
    }

    @Test fun cardStateSaysFailedOrStoppedForAnIdleOutcome() {
        assertEquals("Failed", cardStateLabel(Thread(state = "idle", lastOutcome = "failed")))
        assertEquals("Stopped", cardStateLabel(Thread(state = "idle", lastOutcome = "limit", limitResetsAtMs = now + 3_600_000)))
        assertEquals("Stopped", cardStateLabel(Thread(state = "idle", lastOutcome = "limit")))
        assertEquals("Stopped", cardStateLabel(Thread(state = "idle", lastOutcome = "stopped")))
        assertEquals("Idle", cardStateLabel(Thread(state = "idle", lastOutcome = "")))
        assertEquals("Working", cardStateLabel(Thread(state = "working", lastOutcome = "failed")))
        assertEquals("Idle", stateLabel("idle"))
    }

    @Test fun connectionTextShowsServerStateAndOnlyALivePath() {
        assertEquals("PC · Live · Home network", connectionText("PC", offline = false, pathLabel = "Home network"))
        assertEquals("PC · Live · ZeroTier", connectionText("PC", offline = false, pathLabel = "ZeroTier"))
        assertEquals("PC · Live", connectionText("PC", offline = false, pathLabel = null))
        assertEquals("PC · Offline", connectionText("PC", offline = true, pathLabel = "Tailscale"))
    }

    @Test fun searchStaysOpenWhileOpenedOrAQueryIsSet() {
        assertFalse(searchOpen(opened = false, query = ""))
        assertTrue(searchOpen(opened = true, query = ""))
        assertTrue(searchOpen(opened = false, query = "cl:"))
        assertTrue(searchOpen(opened = true, query = "x"))
    }

    @Test fun settingsMachineLinesNameTheStateAndTheEngineInUse() {
        assertEquals("debian: Online · In use", engineLine("debian", true, true))
        assertEquals("homeLP: Offline", engineLine("homeLP", false, false))
        assertEquals("workLP: Checking…", engineLine("workLP", null, false))
        assertEquals("workLP: Checking… · In use", engineLine("workLP", null, true))
    }

    // Messages and Usage formats (activity contract 5), in UTC and with a non-English default locale.
    private fun <T> utc(block: () -> T): T {
        val zone = TimeZone.getDefault()
        val locale = Locale.getDefault()
        TimeZone.setDefault(TimeZone.getTimeZone("UTC"))
        Locale.setDefault(Locale.GERMANY)
        try { return block() } finally {
            TimeZone.setDefault(zone)
            Locale.setDefault(locale)
        }
    }

    private fun at(text: String) = Instant.parse(text).toEpochMilli()

    @Test fun activityNumbersUseUsGroupingAndDecimals() = utc {
        assertEquals("0", formatCount(0))
        assertEquals("1,234", formatCount(1234))
        assertEquals("1,234,567", formatCount(1_234_567))
        assertEquals("$2,148.62", formatCost(2148.62))
        assertEquals("$0.00", formatCost(0.0))
        assertEquals("$1,000,000.00", formatCost(1_000_000.0))
        assertEquals("Unpriced", formatCost(null))
        val tokens = listOf(0L to "0", 999L to "999", 1000L to "1.0K", 412_300L to "412.3K", 999_949L to "999.9K",
            999_950L to "1.0M", 845_200_000L to "845.2M", 999_950_000L to "1.00B", 1_940_000_000L to "1.94B")
        for ((value, text) in tokens) assertEquals("Tokens $value", text, formatTokens(value))
        assertEquals("38.4%", formatShare(.384))
        assertEquals("0.0%", formatShare(0.0))
        assertEquals("100.0%", formatShare(1.0))
    }

    @Test fun activityTimesAreLocal24HourWithEnglishMonths() = utc {
        val time = at("2026-10-24T16:38:00Z")
        assertEquals("16:38", formatTime(time))
        assertEquals("09:05", formatTime(at("2026-10-24T09:05:59Z")))
        assertEquals("Oct 24", formatDate(time))
        assertEquals("09:00", bucketLabel(at("2026-10-24T09:00:00Z"), unit = "hour", last = false, short = true))
        assertEquals("Now", bucketLabel(at("2026-10-24T09:00:00Z"), unit = "hour", last = true, short = true))
        assertEquals("09:00", bucketLabel(at("2026-10-24T09:00:00Z"), unit = "hour", last = true, short = false))
        assertEquals("Oct 24", bucketLabel(at("2026-10-24T00:00:00Z"), unit = "day", last = false, short = true))
        assertEquals("Today", bucketLabel(at("2026-10-24T00:00:00Z"), unit = "day", last = true, short = true))
        assertEquals("Oct 24", bucketLabel(at("2026-10-24T00:00:00Z"), unit = "day", last = true, short = false))
    }

    @Test fun monthBucketLabelsUseEnglishAndShowYearBoundaries() = utc {
        val july = at("2026-07-01T00:00:00Z")
        val october = at("2026-10-01T00:00:00Z")
        val january = at("2027-01-01T00:00:00Z")
        assertEquals("Jul 2026", bucketLabel(july, "month", last = false, short = true, first = true))
        assertEquals("Jul", bucketLabel(july, "month", last = false, short = true))
        assertEquals("Jan 2027", bucketLabel(january, "month", last = false, short = true))
        assertEquals("This month", bucketLabel(january, "month", last = true, short = true, first = true))
        assertEquals("This month", bucketLabel(october, "month", last = true, short = true))
        assertEquals("October 2026", bucketLabel(october, "month", last = true, short = false))
        assertEquals("July 2026", bucketLabel(july, "month", last = false, short = false))
        assertEquals("January 2027", bucketLabel(january, "month", last = true, short = false))
    }

    // The Usage chart geometry in dp: a 332 dp canvas (360 dp screen), 48 dp left, 2 dp bar gaps; 7 per character.
    private fun centers(n: Int, width: Float = 332f): List<Float> {
        val gap = if (n >= 90) 1f else 2f
        val bw = (width - 48f - gap * (n - 1)) / n
        return List(n) { 48f + it * (bw + gap) + bw / 2 }
    }

    private val measure = { text: String -> 7f * text.length }

    private fun months(from: String, n: Int) = List(n) { at(java.time.YearMonth.parse(from).plusMonths(it.toLong()).atDay(1).toString() + "T00:00:00Z") }

    private fun assertGaps(labels: List<local.asb.companion.ui.AxisLabel>, centers: List<Float>, width: Float) {
        val spans = labels.map {
            val w = measure(it.text)
            // The last label ends at the right edge.
            val cx = if (it.index == centers.size - 1) width - w / 2 else centers[it.index].coerceIn(w / 2, width - w / 2)
            cx - w / 2 to cx + w / 2
        }
        for ((a, b) in spans.zipWithNext()) assertTrue("${a} ${b}", a.second <= b.first - 4f)
        for ((l, r) in spans) assertTrue(l >= 0f && r <= width)
    }

    @Test fun monthAxisLabelsDoNotOverlapAt360Dp() = utc {
        val starts = months("2025-12", 12)
        val labels = axisLabels(starts, "month", centers(12), 332f, 4f, measure)
        assertGaps(labels, centers(12), 332f)
        // The last tick names its bucket (`so far` is in the tooltip).
        assertTrue(labels.last().text, labels.last().text.startsWith("Nov"))
        assertEquals(11, labels.last().index)
        assertTrue(labels.first().text, labels.first().text.matches(Regex("[A-Z][a-z]{2} 20[0-9]{2}")))
    }

    @Test fun monthAxisLabelsNameTheYearOncePerYear() = utc {
        val starts = months("2025-04", 20)
        val labels = axisLabels(starts, "month", centers(20), 332f, 4f, measure)
        assertGaps(labels, centers(20), 332f)
        assertEquals(listOf("May 2025", "Nov", "May 2026", "Nov"), labels.map { it.text })
        val shown = labels
        assertTrue(shown.first().text.endsWith(" 2025"))
        val years = shown.map { java.time.Instant.ofEpochMilli(starts[it.index]).atZone(java.time.ZoneOffset.UTC).year }
        for (k in shown.indices) {
            val firstOfYear = k == 0 || years[k] != years[k - 1]
            assertEquals(shown[k].text, firstOfYear, shown[k].text.contains(" "))
        }
    }

    @Test fun oneBarAndAWideMonthAxis() = utc {
        assertEquals(listOf("Nov 2026"), axisLabels(months("2026-11", 1), "month", centers(1), 332f, 4f, measure).map { it.text })
        val wide = axisLabels(months("2025-12", 12), "month", centers(12, 1000f), 1000f, 4f, measure)
        assertEquals(listOf("Dec 2025", "Jan 2026", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov"),
            wide.map { it.text })
        assertGaps(wide, centers(12, 1000f), 1000f)
    }

    @Test fun dayAndHourAxisLabelsKeepTheirTexts() = utc {
        val days = List(30) { at("2026-10-01T00:00:00Z") + it * 86_400_000L }
        assertEquals(listOf("Oct 5", "Oct 10", "Oct 15", "Oct 20", "Oct 25", "Oct 30"),
            axisLabels(days, "day", centers(30, 1000f), 1000f, 4f, measure).map { it.text })
        val hours = List(24) { at("2026-10-24T00:00:00Z") + it * 3_600_000L }
        assertEquals(listOf("02:00", "05:00", "08:00", "11:00", "14:00", "17:00", "20:00", "23:00"),
            axisLabels(hours, "hour", centers(24, 1000f), 1000f, 4f, measure).map { it.text })
        // The gap rule applies to them too on a narrow chart.
        assertGaps(axisLabels(days, "day", centers(30), 332f, 4f, measure), centers(30), 332f)
    }

    @Test fun monthLabelsNameThePcMonthInAPhoneZoneWestOfThePc() {
        val zone = TimeZone.getDefault()
        TimeZone.setDefault(TimeZone.getTimeZone("America/New_York"))
        try {
            // November 1 2026, 00:00 in Berlin, is October 31 in New York.
            val november = at("2026-10-31T23:00:00Z")
            assertEquals("Nov", bucketLabel(november, "month", last = false, short = true))
            assertEquals("November 2026", bucketLabel(november, "month", last = false, short = false))
            assertEquals(listOf("Nov 2026", "Dec"), axisLabels(listOf(november, at("2026-11-30T23:00:00Z")), "month",
                centers(2, 1000f), 1000f, 4f, measure).map { it.text })
        } finally {
            TimeZone.setDefault(zone)
        }
    }

    @Test fun machineStatesAndLastReport() = utc {
        val report = at("2026-10-25T14:30:00Z")
        assertEquals("Local", machineStateText(ActivityMachine(state = "local")))
        assertEquals("Connected", machineStateText(ActivityMachine(state = "online", lastReportAtMs = report)))
        assertEquals("Offline", machineStateText(ActivityMachine(state = "offline")))
        assertEquals("", lastReportText(ActivityMachine(state = "offline")))
        assertEquals("", lastReportText(ActivityMachine(state = "online", lastReportAtMs = report)))
        assertEquals("Last report Oct 25, 14:30", lastReportText(ActivityMachine(state = "offline", lastReportAtMs = report)))
        assertEquals("Offline · seen Oct 25, 14:30", machineStateLine(ActivityMachine(state = "offline", lastReportAtMs = report)))
        assertEquals("Offline", machineStateLine(ActivityMachine(state = "offline")))
        assertEquals("Connected", machineStateLine(ActivityMachine(state = "online")))
    }

    @Test fun scanLineHasNoNumbersBeforeTheFilesAreListed() {
        assertEquals("", scanText(UsageScan(complete = true, files = 2707, scannedFiles = 2707)))
        assertEquals("Reading usage", scanText(UsageScan(complete = false, files = 0, scannedFiles = 0)))
        assertEquals("Reading usage: 120 of 2,707 files", scanText(UsageScan(complete = false, files = 2707, scannedFiles = 120)))
    }

    @Test fun pricesLineFollowsThePriceStatus() = utc {
        val fetched = at("2026-10-26T08:00:00Z")
        assertEquals("Prices: LiteLLM, Oct 26", pricesText(UsagePrices("LiteLLM", "fresh", fetched, 2131)))
        assertEquals("Prices: LiteLLM, Oct 26", pricesText(UsagePrices("LiteLLM", "cached", fetched, 2131)))
        assertEquals("Prices: loading", pricesText(UsagePrices("LiteLLM", "loading", null, 0)))
        assertEquals("Prices: not available", pricesText(UsagePrices("LiteLLM", "unavailable", null, 0)))
        assertEquals("", pricesText(UsagePrices()))
    }

    @Test fun offlineBandSeenYearAndMachineFactLines() = utc {
        val now = at("2026-11-17T12:00:00Z")
        assertEquals("", offlineBandAge(0, now))
        assertEquals("last update 12m ago", offlineBandAge(now - 12 * 60_000, now))
        assertEquals("Last update 12m ago", lastUpdateText(now - 12 * 60_000, now))
        assertEquals("Oct 12, 2025", formatDateYear(at("2025-10-12T09:00:00Z"), now))
        assertEquals("Oct 12", formatDateYear(at("2026-10-12T09:00:00Z"), now))
        val line = machineStateLine(ActivityMachine(state = "offline", lastReportAtMs = at("2026-10-25T14:30:00Z")), now)
        val m = { text: String -> 6f * text.length }
        assertEquals(listOf("Offline · seen\u00a0Oct\u00a025,\u00a014:30"), factLines(line, 1000f, m))
        assertEquals(listOf("Offline", "seen\u00a0Oct\u00a025,\u00a014:30"), factLines(line, 112f, m))
        assertEquals(listOf("Offline", "seen Oct 25, 14:30"), factLines(line, 50f, m))
    }

    @Test fun bucketProgressPartialFirstAndAxisLabels() = utc {
        val utcZone = ZoneId.of("UTC")
        val now = at("2026-10-26T16:40:00Z")
        assertEquals("minute 29 of 60", bucketProgress("hour", at("2026-10-26T16:00:00Z"), at("2026-10-26T16:28:59Z"), utcZone))
        assertEquals("hour 17 of 24", bucketProgress("day", at("2026-10-26T00:00:00Z"), now, utcZone))
        assertEquals("day 26 of 31", bucketProgress("month", at("2026-10-01T00:00:00Z"), now, utcZone))
        // Phone in another time zone counts the PC's days, and DST days keep 23/25 hours.
        val berlin = ZoneId.of("Europe/Berlin")
        val spring = LocalDate.of(2026, 3, 29).atStartOfDay(berlin).toInstant().toEpochMilli()
        assertEquals("hour 6 of 23", bucketProgress("day", spring, spring + 5 * 3_600_000L, berlin))
        val berlinStart = LocalDate.of(2026, 10, 1).atStartOfDay(berlin).toInstant().toEpochMilli()
        val berlinNow = LocalDateTime.of(2026, 10, 26, 16, 40).atZone(berlin).toInstant().toEpochMilli()
        assertEquals("day 26 of 31", bucketProgress("month", berlinStart, berlinNow, ZoneId.of("America/Lima")))
        assertEquals("This week so far · day 1 of 7", tooltipTitle(at("2026-10-26T00:00:00Z"), "week", last = true, nowMs = now))
        val weeks = List(18) { 1782691200000L + it * 7 * 86_400_000L }
        assertEquals("From Jul 1", partialFirstLabel("week", weeks, 1782907200000L))
        assertNull(partialFirstLabel("day", weeks, 1782907200000L))
        val hours = List(24) { at("2026-11-08T17:00:00Z") + it * 3_600_000L }
        assertEquals(listOf("Sun 19:00", "22:00", "Mon 01:00", "04:00", "07:00", "10:00", "13:00", "16:00"),
            axisLabels(hours, "hour", List(24) { it * 800f / 23 }, 800f, 4f, measure, endGap = 16f).map { it.text })
        assertEquals(listOf("Sun 18:00", "Mon 00:00", "06:00", "12:00"),
            evenAxisLabels(hours, "hour", List(24) { 30f + it * 30f }, 760f, 4f, measure).map { it.text })
    }
}
