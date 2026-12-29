package local.asb.companion

import androidx.compose.ui.geometry.Offset
import java.time.Instant
import java.util.TimeZone
import local.asb.companion.data.APP_COLORS
import local.asb.companion.data.APP_ORDER
import local.asb.companion.data.USAGE_PERIODS
import local.asb.companion.data.periodLabel
import local.asb.companion.data.periodShortLabel
import local.asb.companion.data.USAGE_APP_ORDER
import local.asb.companion.data.ActivityMachine
import local.asb.companion.data.ActivityBuckets
import local.asb.companion.data.CostParts
import local.asb.companion.data.UsageNone
import local.asb.companion.data.UsageRecord
import local.asb.companion.data.UsageRow
import local.asb.companion.data.UsageSession
import local.asb.companion.data.UsageSessions
import local.asb.companion.data.appLabel
import local.asb.companion.data.usageAppKey
import local.asb.companion.data.makerRows
import local.asb.companion.ui.appMark
import local.asb.companion.data.ActivityUsage
import local.asb.companion.data.AsbJson
import local.asb.companion.data.Metric
import local.asb.companion.data.TokenParts
import local.asb.companion.data.appRows
import local.asb.companion.data.chartBars
import local.asb.companion.data.chartLabelShown
import local.asb.companion.data.chartSeries
import local.asb.companion.data.costShares
import local.asb.companion.data.machineHue
import local.asb.companion.data.machineRows
import local.asb.companion.data.modelRows
import local.asb.companion.data.niceStep
import local.asb.companion.data.roundArcs
import local.asb.companion.data.toggleMachine
import local.asb.companion.data.tokenShares
import local.asb.companion.data.unpricedNote
import local.asb.companion.data.usageAxis
import local.asb.companion.data.usageChartAxis
import local.asb.companion.data.usageCostBasis
import local.asb.companion.data.usageFigures
import local.asb.companion.data.usageBucketRunning
import local.asb.companion.data.usageRefreshMs
import local.asb.companion.data.usageRingNote
import local.asb.companion.data.usageSessions
import local.asb.companion.data.keptUsage
import local.asb.companion.data.usageTotals
import local.asb.companion.net.OLDER_ENGINE
import local.asb.companion.ui.BarGeom
import local.asb.companion.ui.SO_FAR_ALPHA
import local.asb.companion.ui.appSplit
import local.asb.companion.ui.arcShare
import local.asb.companion.ui.barAlpha
import local.asb.companion.ui.barDescription
import local.asb.companion.ui.chartSummary
import local.asb.companion.ui.errorCopy
import local.asb.companion.ui.formatTokens
import local.asb.companion.ui.measureColumns
import local.asb.companion.ui.moreSessionsLabel
import local.asb.companion.ui.rankedHeadName
import local.asb.companion.ui.rowWord
import local.asb.companion.ui.scrubIndex
import local.asb.companion.ui.sessionMachine
import local.asb.companion.ui.sessionScope
import local.asb.companion.ui.sessionSpoken
import local.asb.companion.ui.tipOrder
import local.asb.companion.ui.tipPlace
import local.asb.companion.ui.trackStart
import local.asb.companion.ui.usageChartTitle
import local.asb.companion.ui.usageEmptyWords
import local.asb.companion.ui.usageTotalsTitle
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class ActivityTest {
    private val base = 1_793_000_000_000L
    private val day = 86_400_000L

    @Test fun theLastBucketIsPartialWhileItHoldsNow() {
        val hour = 3_600_000L
        val hourly = ActivityUsage(buckets = ActivityBuckets("hour", listOf(0L, hour)))
        assertTrue(usageBucketRunning(hourly.copy(nowMs = hour)))
        assertTrue(usageBucketRunning(hourly.copy(nowMs = 2 * hour - 1)))
        assertFalse(usageBucketRunning(hourly.copy(nowMs = 2 * hour)))
        assertFalse(usageBucketRunning(hourly.copy(nowMs = hour - 1)))
        val daily = ActivityUsage(buckets = ActivityBuckets("day", listOf(0L, day)))
        assertTrue(usageBucketRunning(daily.copy(nowMs = 2 * day - 1)))
        assertFalse(usageBucketRunning(daily.copy(nowMs = 2 * day)))
        // The reply can specify a shorter day over a daylight saving change.
        val end = day + 23 * hour
        val shortened = daily.copy(buckets = daily.buckets.copy(endMs = end))
        assertFalse(usageBucketRunning(shortened.copy(nowMs = end)))
        assertTrue(usageBucketRunning(shortened.copy(nowMs = end - 1)))
        assertNull(daily.buckets.endMs)
        assertFalse(usageBucketRunning(ActivityUsage()))
    }

    @Test fun machineHuesRepeatInMachineOrder() {
        assertEquals(listOf("#b692c3", "#7cc48a", "#00898a", "#d6a15e", "#e38fb0", "#b4b86c", "#b692c3"), (0..6).map(::machineHue))
    }

    private val usageJson = """
        {"period":"30d","nowMs":${base + 3 * day},
         "buckets":{"unit":"day","startsMs":[$base,${base + day},${base + 2 * day}]},
         "machines":[
           {"machineId":"m1","name":"Alpha","self":true,"state":"local"},
           {"machineId":"m2","name":"Beta","state":"online"},
           {"machineId":"m3","name":"Gamma","state":"offline","lastReportAtMs":$base}],
         "records":[
           {"machineId":"m1","app":"claude","model":"model-a","bucket":0,
            "tokens":{"uncached":100,"cacheRead":1000,"cacheWrite":200,"output":50},
            "cost":{"uncached":0.1,"cacheRead":0.2,"cacheWrite":0.3,"output":0.4,"total":1.0,"savings":0.5}},
           {"machineId":"m1","app":"codex","model":"model-b","bucket":1,
            "tokens":{"uncached":10,"cacheRead":20,"cacheWrite":30,"output":40},
            "cost":{"uncached":0.5,"cacheRead":0.5,"cacheWrite":0.5,"output":1.0,"total":2.5,"savings":0.25}},
           {"machineId":"m2","app":"claude","model":"model-a","bucket":2,
            "tokens":{"uncached":1,"cacheRead":2,"cacheWrite":3,"output":4},
            "cost":{"uncached":0.1,"cacheRead":0.2,"cacheWrite":0.2,"output":0.25,"total":0.75,"savings":0}},
           {"machineId":"m2","app":"opencode","model":"model-x","bucket":2,
            "tokens":{"uncached":1000,"cacheRead":0,"cacheWrite":0,"output":500},"cost":null},
           {"machineId":"m3","app":"codex","model":"model-y","bucket":1,
            "tokens":{"uncached":5,"cacheRead":5,"cacheWrite":5,"output":5}}],
         "prices":{"source":"LiteLLM","status":"fresh","fetchedAtMs":$base,"models":2131},
         "scan":{"complete":true,"files":3,"scannedFiles":3}}
    """.trimIndent()

    private val usage = AsbJson.decodeFromString<ActivityUsage>(usageJson)

    @Test fun usageTotalsAreConsistent() {
        val totals = usageTotals(usage)
        assertEquals(4.25, totals.cost, .01)
        assertEquals(2980L, totals.tokens)
        assertEquals(totals.cost, totals.byMachine.values.sumOf { it.cost }, .01)
        assertEquals(totals.cost, totals.byApp.values.sumOf { it.cost }, .01)
        assertEquals(totals.cost, totals.models.sumOf { it.cost ?: 0.0 }, .01)
        assertEquals(totals.tokens, totals.byMachine.values.sumOf { it.tokens })
        assertEquals(totals.tokens, totals.byApp.values.sumOf { it.tokens })
        assertEquals(totals.tokens, totals.models.sumOf { it.tokens })
        // Processed = the four parts.
        assertEquals(totals.tokens, totals.parts.uncached + totals.parts.cacheRead + totals.parts.cacheWrite + totals.parts.output)
        assertEquals(TokenParts(uncached = 1116, cacheRead = 1027, cacheWrite = 238, output = 599), totals.parts)
        // The rows and the chart add up to the same totals.
        for (metric in Metric.entries) {
            val total = if (metric == Metric.COST) totals.cost else totals.tokens.toDouble()
            assertEquals(total, machineRows(totals, metric).sumOf { it.value }, .01)
            assertEquals(total, appRows(totals, metric).sumOf { it.value }, .01)
            assertEquals(1.0, machineRows(totals, metric).sumOf { it.share }, .001)
            for (byMachine in listOf(false, true)) assertEquals(total, chartBars(totals, byMachine, metric).sumOf { it.sum() }, .01)
        }
        assertEquals(listOf(3.5, .75, 0.0), machineRows(totals, Metric.COST).map { it.value })
        assertEquals(listOf("codex", "claude", "opencode"), chartSeries(totals, false))
        assertEquals(listOf("m1", "m2", "m3"), chartSeries(totals, true))
        val figures = usageFigures(totals)
        assertEquals(listOf("Cost", "Processed tokens", "Cache savings"), figures.map { it.label })
        assertEquals(listOf(null, 2980L, null), figures.map { it.tokens })
        assertEquals(totals.cost, figures.first().cost!!, .001)
        assertEquals(.75, figures.last().cost!!, .001)
        assertEquals(1.0, tokenShares(totals).sumOf { it.share }, .001)
        assertEquals(listOf("Cache read", "Cache write", "Uncached input", "Output"), tokenShares(totals).map { it.label })
        assertEquals(totals.cost, costShares(totals).sumOf { it.value }, .01)
    }

    @Test fun unpricedNoteIsSingularOrPlural() {
        assertEquals("model-x, model-y are unpriced: 1.5K tokens not in the cost.", unpricedNote(usageTotals(usage), ::formatTokens))
        assertEquals("model-x is unpriced: 1.5K tokens not in the cost.", unpricedNote(usageTotals(usage, setOf("m3")), ::formatTokens))
        assertNull(unpricedNote(usageTotals(usage, setOf("m2", "m3")), ::formatTokens))
    }

    @Test fun modelRowsSortByTheMetricWithUnpricedLast() {
        val totals = usageTotals(usage)
        assertEquals(listOf("model-b", "model-a", "model-x", "model-y"), modelRows(totals, Metric.COST).map { it.model })
        assertEquals(listOf(null, null), modelRows(totals, Metric.COST).takeLast(2).map { it.cost })
        assertEquals(listOf("model-x", "model-a", "model-b", "model-y"), modelRows(totals, Metric.TOKENS).map { it.model })
        assertEquals(listOf("m1", "m2"), totals.models.single { it.model == "model-a" }.machineIds)
    }

    @Test fun theLastMachineThatIsOnStaysOn() {
        val ids = listOf("m1", "m2", "m3")
        assertEquals(setOf("m1"), toggleMachine(ids, emptySet(), "m1"))
        assertEquals(emptySet<String>(), toggleMachine(ids, setOf("m1"), "m1"))
        assertEquals(setOf("m1", "m2"), toggleMachine(ids, setOf("m1"), "m2"))
        assertEquals(setOf("m1", "m2"), toggleMachine(ids, setOf("m1", "m2"), "m3"))
        val totals = usageTotals(usage, setOf("m1", "m2"))
        assertEquals(listOf("m3"), totals.machineIds)
        assertEquals(20L, totals.tokens)
        assertEquals(0.0, totals.cost, .001)
    }

    @Test fun roundChartArcsFollowThePreview() {
        val totals = usageTotals(usage)
        val arcs = roundArcs(usage, totals, Metric.COST)
        val machineArcs = arcs.filter { it.app == null }
        // m3 has no cost, so two machines with a 1.5° gap each.
        assertEquals(listOf("m1", "m2"), machineArcs.map { it.machineId })
        assertEquals(-90.0, machineArcs[0].a0, 1e-9)
        assertEquals(357.0, machineArcs.sumOf { it.a1 - it.a0 }, 1e-6)
        assertEquals(357.0 * 3.5 / 4.25, machineArcs[0].a1 - machineArcs[0].a0, 1e-6)
        assertEquals(listOf("#b692c3", "#7cc48a"), machineArcs.map { it.color })
        // Apps sit inside their machine's range, 0.6° apart.
        val m1Apps = arcs.filter { it.machineId == "m1" && it.app != null }
        assertEquals(listOf("codex", "claude"), m1Apps.map { it.app })
        assertEquals(machineArcs[0].a1 - machineArcs[0].a0 - .6, m1Apps.sumOf { it.a1 - it.a0 }, 1e-6)
        assertTrue(arcs.all { it.a1 - it.a0 >= .5 })
        assertEquals(listOf(109f, 131f), listOf(machineArcs[0].r0, machineArcs[0].r1))
        assertEquals(listOf(134f, 146f), listOf(m1Apps[0].r0, m1Apps[0].r1))
        assertEquals(3, roundArcs(usage, totals, Metric.TOKENS).count { it.app == null })
    }

    @Test fun chartTicksAndLabels() {
        assertEquals(1.0, niceStep(0.0), 0.0)
        assertEquals(2.5, niceStep(2.1), 1e-9)
        assertEquals(500.0, niceStep(420.0), 1e-9)
        assertEquals(1000.0, niceStep(501.0), 1e-9)
        assertEquals((0..6).toList(), (0..6).filter { chartLabelShown(7, "day", it) })
        assertEquals(listOf(4, 9, 14, 19, 24, 29), (0..29).filter { chartLabelShown(30, "day", it) })
        assertEquals(listOf(14, 29, 44, 59, 74, 89), (0..89).filter { chartLabelShown(90, "day", it) })
        assertEquals(listOf(2, 5, 8, 11, 14, 17, 20, 23), (0..23).filter { chartLabelShown(24, "hour", it) })
    }

    @Test fun usagePeriodButtonsUseShortLabels() {
        assertEquals(listOf("24h", "7d", "30d", "90d", "All"), USAGE_PERIODS.map { periodShortLabel(it) })
        assertEquals("All time", periodLabel("all"))
    }

    @Test fun allTimeUsesMonthLabelsAtTheRequiredIntervals() {
        assertEquals(listOf("24h", "7d", "30d", "90d", "all"), USAGE_PERIODS)
        assertEquals("All time", periodLabel("all"))
        val cases = listOf(
            4 to listOf(0, 1, 2, 3),
            12 to (0..11).toList(),
            13 to listOf(0, 3, 6, 9, 12),
            36 to listOf(2, 5, 8, 11, 14, 17, 20, 23, 26, 29, 32, 35),
            37 to listOf(0, 12, 24, 36),
        )
        for ((count, expected) in cases) assertEquals(expected, (0 until count).filter { chartLabelShown(count, "month", it) })
    }

    @Test fun allTimeRefetchesEveryMinuteButEveryTwoSecondsWhileScanning() {
        val all = usage.copy(period = "all")
        assertEquals(60_000L, usageRefreshMs(all))
        assertEquals(2_000L, usageRefreshMs(all.copy(scan = all.scan.copy(complete = false))))
        assertEquals(2_000L, usageRefreshMs(all.copy(prices = all.prices.copy(status = "loading", fetchedAtMs = null))))
        assertEquals(10_000L, usageRefreshMs(usage.copy(period = "30d")))
    }

    @Test fun aPollThatChangesOnlyTheTimeKeepsTheOldReply() {
        assertSame(usage, keptUsage(usage, usage.copy(nowMs = usage.nowMs + 10_000)))
        val changed = usage.copy(nowMs = usage.nowMs + 10_000, records = usage.records.drop(1))
        assertSame(changed, keptUsage(usage, changed))
        val first = usage.copy()
        assertSame(first, keptUsage(null, first))
    }

    @Test fun usageRefetchesEveryTwoSecondsWhileScanningOrLoadingPrices() {
        assertEquals(10_000L, usageRefreshMs(null))
        assertEquals(10_000L, usageRefreshMs(usage))
        assertEquals(2_000L, usageRefreshMs(usage.copy(scan = usage.scan.copy(complete = false))))
        assertEquals(2_000L, usageRefreshMs(usage.copy(prices = usage.prices.copy(status = "loading", fetchedAtMs = null))))
        assertEquals(10_000L, usageRefreshMs(usage.copy(prices = usage.prices.copy(status = "unavailable", fetchedAtMs = null))))
        val loading = AsbJson.decodeFromString<ActivityUsage>("""{"prices":{"source":"LiteLLM","status":"loading","fetchedAtMs":null,"models":0}}""")
        assertNull(loading.prices.fetchedAtMs)
        assertEquals(base, usage.prices.fetchedAtMs)
    }

    @Test fun usageAppsExtendTheChartOrder() {
        val apps = listOf("codex", "claude", "grok", "pi", "cursor", "antigravity", "mcode")
        val reply = usage.copy(records = apps.map { UsageRecord(machineId = "m1", app = it, tokens = TokenParts(output = 100)) })
        val totals = usageTotals(reply)
        val expected = listOf("codex", "claude", "opencode", "antigravity", "grok", "pi", "mcode", "")
        assertEquals(expected, totals.apps)
        assertEquals(100L, totals.byApp.getValue("").tokens)
        assertEquals(expected, chartSeries(totals, false))
        assertEquals(expected, machineRows(totals, Metric.TOKENS).first().segments.map { it.first })
        assertEquals(expected.filter { it != "opencode" }, roundArcs(reply, totals, Metric.TOKENS).mapNotNull { it.app })
        assertTrue(totals.apps.all { it in APP_COLORS })
        assertEquals(listOf("Antigravity", "Grok", "Pi", "MiniMax Code"), USAGE_APP_ORDER.drop(3).map(::appLabel))
        assertEquals(listOf("#4f8fe0", "#e8e46a", "#c678dd", "#e0705a"), USAGE_APP_ORDER.drop(3).map { APP_COLORS.getValue(it) })
        assertEquals(APP_ORDER, usageTotals(reply.copy(records = reply.records.take(1))).apps)
        assertEquals(APP_ORDER, usageTotals(reply, setOf("m1")).apps)
        assertEquals(APP_ORDER, usageTotals(reply.copy(records = reply.records.map { it.copy(tokens = TokenParts(), app = "pi") })).apps)
        for (app in listOf("antigravity", "grok", "pi", "mcode")) {
            assertEquals(app, usageAppKey(app))
        }
        assertEquals("", usageAppKey("cursor"))
    }

    @Test fun usageAppMarksKeepExistingMarks() {
        assertEquals(R.drawable.ic_provider_openai, appMark("codex"))
        assertEquals(R.drawable.ic_provider_claude, appMark("claude"))
        assertEquals(R.drawable.ic_provider_opencode, appMark("opencode"))
        assertEquals(R.drawable.ic_machine, appMark("x"))
        assertEquals(R.drawable.ic_machine, appMark(""))
        assertEquals(R.drawable.ic_provider_antigravity, appMark("antigravity"))
        assertEquals(R.drawable.ic_provider_pi, appMark("pi"))
        assertEquals(R.drawable.ic_terminal, appMark("grok"))
    }

    private val makerUsage = ActivityUsage(machines = listOf(ActivityMachine(machineId = "m1"), ActivityMachine(machineId = "m2")),
        records = listOf(
            UsageRecord(machineId = "m1", maker = "Anthropic", tokens = TokenParts(output = 100), cost = CostParts(total = 2.0)),
            UsageRecord(machineId = "m1", maker = "Xiaomi MiMo", tokens = TokenParts(output = 1000)),
            UsageRecord(machineId = "m1", maker = "Other", tokens = TokenParts(output = 500), cost = CostParts(total = 3.0)),
            UsageRecord(machineId = "m1", maker = "Google", tokens = TokenParts(output = 200)),
            UsageRecord(machineId = "m1", maker = "Anthropic", tokens = TokenParts(output = 50)),
            UsageRecord(machineId = "m2", maker = "OpenAI", tokens = TokenParts(output = 4000), cost = CostParts(total = 8.0)),
        ))

    @Test fun makerRowsSortByMetricAndKeepOtherLast() {
        val totals = usageTotals(makerUsage, setOf("m2"))
        assertEquals(setOf("Anthropic", "Other"), totals.pricedMakers)
        assertEquals(totals.cost, totals.byMaker.values.sumOf { it.cost }, .001)
        assertEquals(totals.tokens, totals.byMaker.values.sumOf { it.tokens })
        val cost = makerRows(totals, Metric.COST)
        assertEquals(listOf("Anthropic", "Xiaomi MiMo", "Google", "Other"), cost.map { it.key })
        assertEquals(listOf(false, true, true, false), cost.map { it.unpriced })
        assertEquals(listOf(2.0, 0.0, 0.0, 3.0), cost.map { it.value })
        assertEquals(listOf(.4, 0.0, 0.0, .6), cost.map { it.share })
        val tokens = makerRows(totals, Metric.TOKENS)
        assertEquals(listOf("Xiaomi MiMo", "Google", "Anthropic", "Other"), tokens.map { it.key })
        assertTrue(tokens.none { it.unpriced })
        for (metric in Metric.entries) {
            val rows = makerRows(totals, metric)
            assertEquals(1.0, rows.sumOf { it.share }, .001)
            assertTrue(rows.all { it.segments == listOf(it.key to it.value) })
        }
        assertEquals("OpenAI", makerRows(usageTotals(makerUsage, setOf("m1")), Metric.COST).single().key)
    }

    @Test fun makerRowsHandleTiesZeroCostsAndNoTokens() {
        val reply = makerUsage.copy(records = listOf("Z", "A", "Other").flatMap { maker -> listOf(
            UsageRecord(machineId = "m1", maker = maker, tokens = TokenParts(output = 10), cost = CostParts()),
            UsageRecord(machineId = "m1", maker = "Unpriced $maker", tokens = TokenParts(output = 20)),
        ) } + UsageRecord(machineId = "m1", maker = "No tokens"))
        val totals = usageTotals(reply)
        val rows = makerRows(totals, Metric.COST)
        assertEquals(listOf("A", "Z", "Unpriced A", "Unpriced Other", "Unpriced Z", "Other"), rows.map { it.key })
        assertTrue(rows.all { it.share == 0.0 })
        assertFalse(rows.first().unpriced)
        assertEquals(listOf("Unpriced A", "Unpriced Other", "Unpriced Z", "A", "Z", "Other"),
            makerRows(totals, Metric.TOKENS).map { it.key })
        assertTrue(makerRows(usageTotals(ActivityUsage()), Metric.COST).isEmpty())
    }

    @Test fun missingBlankAndNonStringMakersCountAsOther() {
        for (field in listOf("", "null", "42", "true", "[]", "{}", "\"\"", "\"   \"")) {
            val maker = if (field == "") "" else ",\"maker\":$field"
            val reply = AsbJson.decodeFromString<ActivityUsage>("""{"machines":[{"machineId":"m1"}],
                "records":[{"machineId":"m1","tokens":{"output":10}$maker,"future":true}]}""")
            val totals = usageTotals(reply)
            assertEquals(setOf("Other"), totals.byMaker.keys)
            assertEquals(10L, totals.byMaker.getValue("Other").tokens)
            assertTrue(makerRows(totals, Metric.COST).single().unpriced)
        }
    }

    @Test fun usageAxisChartsTooltipsAndNotes() {
        assertEquals(500.0 to 4, usageAxis(1650.0))
        assertEquals(1000.0 to 3, usageAxis(2470.0))
        val (step, lines) = usageChartAxis(9.26)
        assertTrue(step * lines >= 9.26 * 1.08 - 1e-9 && lines in 3..4)
        assertEquals(1.0 to 3, usageChartAxis(0.0))
        val now = 1_800_000_000_000L
        val running = ActivityBuckets("day", List(7) { now - 6 * day + it * day }, endMs = now + day)
        assertEquals(SO_FAR_ALPHA, barAlpha(6, 7, usageBucketRunning(ActivityUsage("all", now + 1, running))))
        assertEquals(1f, barAlpha(5, 7, usageBucketRunning(ActivityUsage("all", now + 1, running))))
        assertEquals(listOf(1, 0, 3, 2), tipOrder(listOf(2.0, 5.0, 0.0, 1.0)))
        assertEquals(Offset(35f, 52f), tipPlace(100f, 130f, 200f, 360f, 242f, 160f, 140f, 8f))
        assertEquals(98f, tipPlace(60f, 90f, 10f, 360f, 242f, 160f, 140f, 8f).x)
        val geom = BarGeom(48f, 360f, 24, 2f)
        assertEquals(0, scrubIndex(geom, 48f, null))
        assertEquals(7, scrubIndex(geom, 10f, 7))
        assertEquals(51f, trackStart(100f, .5f, 1f), 1e-6f)
        assertEquals("still\u00a0reading · 2\u00a0of\u00a03\u00a0machines · without\u00a01\u00a0unpriced\u00a0model",
            usageRingNote(true, 2, 3, true, 10, 1))
        assertEquals("Totals (still reading)", usageTotalsTitle(true))
        assertEquals("Monthly cost (still reading)", usageChartTitle("month", cost = true, scanning = true))
        val zone = TimeZone.getDefault()
        TimeZone.setDefault(TimeZone.getTimeZone("UTC"))
        try {
            val hours = List(24) { Instant.parse("2026-11-16T17:00:00Z").toEpochMilli() + it * 3_600_000L }
            val sums = List(24) { if (it == 21) 1.2 else .1 }
            assertEquals("Usage over time, 24 hours. Highest: 14:00, \$1.20.", chartSummary("24h", "hour", hours, sums, Metric.COST))
            assertEquals("Mon 22:00: Total \$1.20, Claude Code \$1.00",
                barDescription("Mon 22:00", "\$1.20", listOf("Claude Code" to "\$1.00")))
        } finally { TimeZone.setDefault(zone) }
        val totals = usageTotals(makerUsage)
        assertEquals("if\u00a0paid\u00a0at\u00a0API\u00a0prices · without\u00a01\u00a0unpriced\u00a0model", usageCostBasis(totals))
        val arcs = roundArcs(makerUsage, totals, Metric.COST)
        assertTrue(arcShare(arcs.first(), mapOf("m1" to "Desk", "m2" to "Lab")).endsWith("of total"))
        assertEquals("Codex \$1.00, Claude Code \$2.00",
            appSplit(UsageRow("m1", 3.0, 1.0, listOf("codex" to 1.0, "claude" to 2.0)), Metric.COST))
    }

    @Test fun usageSessionsRankingPagingAndOverviewRows() {
        val desk = (1..10).map { UsageSession("m1", "d$it", "claude", "Desk $it", TokenParts(output = (11 - it) * 100L), it.toDouble()) }
        val lab = listOf(UsageSession("m2", "lb", "codex", "Same", TokenParts(output = 3000), 30.0),
            UsageSession("m2", "la", "codex", "Same", TokenParts(output = 3000), 30.0))
        val start = Instant.parse("2026-11-01T00:00:00Z").toEpochMilli()
        val reply = ActivityUsage(
            buckets = ActivityBuckets("day", listOf(start)),
            machines = listOf(ActivityMachine("m1", "Desk", state = "local"), ActivityMachine("m2", "Lab", state = "offline", lastReportAtMs = start - 1),
                ActivityMachine("m3", "Box", state = "online")),
            records = listOf(
                UsageRecord("m1", "claude", "a", "", 0, TokenParts(uncached = desk.sumOf { it.tokens.processed } + 50), CostParts(total = desk.sumOf { it.cost } + 2)),
                UsageRecord("m2", "codex", "b", "", 0, TokenParts(uncached = 6000), CostParts(total = 60.0)),
                UsageRecord("m3", "codex", "c", "", 0, TokenParts(uncached = 70), null),
            ),
            sessions = UsageSessions(desk + lab, mapOf("m1" to 10, "m2" to 2), mapOf("m1" to UsageNone(TokenParts(uncached = 50), 2.0))),
        )
        val totals = usageTotals(reply)
        val first = usageSessions(reply, totals, Metric.COST)!!
        assertEquals(listOf("la", "lb", "d10", "d9", "d8", "d7", "d6", "d5"), first.rows.map { it.id })
        assertEquals("Other sessions (4)" to 4, first.other!!.label to first.other!!.next)
        assertEquals(totals.cost, first.rows.sumOf { it.cost } + first.other!!.cost, 1e-6)
        assertEquals(12, usageSessions(reply, totals, Metric.COST, 16)!!.rows.size)
        assertNull(usageSessions(reply.copy(sessions = null), totals, Metric.COST))
        assertEquals("Show 4 more sessions", moreSessionsLabel(4))
        assertEquals("Lab (offline)", sessionMachine("Lab", true))
        assertEquals(listOf("Cost", "Tokens"), measureColumns(Metric.COST))
        assertEquals("Tokens, sorted from high to low", rankedHeadName(Metric.TOKENS))
        assertEquals("Desk 10, Claude Code, Desk, \$10.00, 10.0% of the cost",
            sessionSpoken("Desk 10", "Claude Code", "Desk", "\$10.00", .1, Metric.COST))
        assertNotEquals(sessionScope("7d", Metric.COST, listOf("m1")), sessionScope("30d", Metric.COST, listOf("m1")))
        assertEquals(listOf(null, null, "Unpriced"), machineRows(totals, Metric.COST, reply).map(::rowWord))
        val parsed = AsbJson.decodeFromString<ActivityUsage>(
            """{"period":"all","buckets":{"unit":"week","startsMs":[0],"firstMs":1000},"sessions":{"rows":[],"counts":{}}}""")
        assertEquals(1000L, parsed.buckets.firstMs)
        assertTrue(parsed.sessions != null)
    }

    @Test fun olderPcUsageErrorsAndEmptyWords() {
        val usage = errorCopy(OLDER_ENGINE)
        assertEquals("Update ASB on the PC to see usage.", usage.sentence)
        assertFalse(usage.retry)
        assertEquals("Update ASB on the PC to see All time.",
            errorCopy("This PC runs an older ASB. Update ASB on the PC to see All time.").sentence)
        assertTrue(errorCopy("Could not reach ASB. Check the PC and Wi-Fi, then try again.").retry)
        assertEquals("No usage yet" to null, usageEmptyWords("all"))
        assertEquals("No usage in the last 7 days" to "Show all time", usageEmptyWords("7d"))
    }
}
